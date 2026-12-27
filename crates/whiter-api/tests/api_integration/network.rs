//! Networks, firewalls, flows, tunnels, the tailnet, and the reverse proxy.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::get;
use serde_json::Value;
use whiter_core::{
    FlowDirection, FlowEvent, FlowVerdict, StubNetworkBackend, WorkloadStatus, generate_tunnel_keys,
};
use whiter_proxy::{Proxy, ProxyConfig};

use crate::support::{
    TestApp, TestError, TestResult, has_event, run_async, test_config, text, vm_spec,
};
use crate::telemetry::{connect, next_event, serve};

async fn start() -> Result<(TestApp, Arc<StubNetworkBackend>), TestError> {
    let mut app = TestApp::start(&test_config(false)).await?;
    let network = Arc::new(StubNetworkBackend::default());
    app.state.network = Some(network.clone());
    let config = ProxyConfig {
        http: Some(([127, 0, 0, 1], 0).into()),
        ..ProxyConfig::default()
    };
    let proxy = Proxy::start(config, app.state.store.clone()).await?;
    app.state.proxy = Some(Arc::new(proxy));
    app.router = whiter_api::build_router(app.state.clone());
    Ok((app, network))
}

fn json(text: &str) -> Result<Value, TestError> {
    Ok(serde_json::from_str(text)?)
}

/// VM 200 in `prod-core` with a network card on `bridge`, and more settings.
fn vm(vmid: u32, bridge: &str, more: &str) -> Result<Value, TestError> {
    let mut spec = vm_spec(vmid, "prod-core", &format!("vm-{vmid}"));
    let entries = spec.as_object_mut().ok_or("not an object")?;
    let hardware = format!(
        r#"{{"devices": [{{"type": "nic", "network": {{"mode": "bridge", "bridge": "{bridge}"}}}}]}}"#
    );
    entries.insert("vm".to_owned(), json(&hardware)?);
    if let Value::Object(more) = json(more)? {
        entries.extend(more);
    }
    Ok(spec)
}

#[test]
fn workloads_get_addresses_and_names() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        app.add_project("dev").await?;
        let other = app.user("dev-op", "operator", "dev").await?;
        let uri = "/api/v1/networks/lan1";
        let put = async |body: &str| {
            app.send(Method::PUT, uri, &app.admin, Some(json(body)?))
                .await
        };
        let (status, _) = put(r#"{"dhcp": {}}"#).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "without an address");
        let served = r#"{"address": "10.1.0.1/24", "nat": true, "dhcp": {"last": "10.1.0.9"}}"#;
        let (status, body) = put(served).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        for vmid in [200, 201] {
            app.call(
                Method::POST,
                "/api/v1/workloads",
                Some(vm(vmid, "lan1", "{}")?),
            )
            .await?;
        }
        app.call(Method::POST, "/api/v1/workloads/200/start", None)
            .await?;
        let service = network.snapshot().addresses.remove("lan1");
        let service = service.ok_or("not served")?;
        let mac = |vmid: u32| -> Result<String, TestError> {
            let workload = app.workload(vmid)?;
            let port = workload.network_ports().next().ok_or("no network card")?;
            Ok(port.mac.to_owned())
        };
        let first = service.served(&mac(200)?).ok_or("no address")?;
        assert_eq!(first.name, "vm-200");
        assert!(first.address.octets()[3] <= 9 && service.hosts.len() == 2);

        let list = "/api/v1/networks";
        let networks = app.call(Method::GET, list, None).await?;
        let leases = networks.pointer("/0/leases").and_then(Value::as_array);
        let leases = leases.ok_or("no leases")?;
        assert!(leases.iter().any(|lease| {
            text(lease, "name") == "vm-200" && text(lease, "address") == first.address.to_string()
        }));
        // Others only see that the network exists.
        let (_, networks) = app.send(Method::GET, list, &other, None).await?;
        assert!(networks.pointer("/0/name").is_some());
        assert!(networks.pointer("/0/leases").is_none());

        // The address stays the same until the workload is gone.
        app.call(Method::DELETE, "/api/v1/workloads/201", None)
            .await?;
        app.state.refresh_addresses().await?;
        let service = network.snapshot().addresses.remove("lan1");
        let service = service.ok_or("not served")?;
        assert_eq!(service.hosts.len(), 1);
        assert_eq!(
            service.served(&mac(200)?).map(|host| host.address),
            Some(first.address)
        );

        // A server that does not start is reported, and the network works anyway.
        network.refuse(Some("port 67 is in use"));
        app.state.refresh_addresses().await?;
        let networks = app.call(Method::GET, list, None).await?;
        assert_eq!(networks.pointer("/0/active"), Some(&Value::Bool(true)));
        let error = networks.pointer("/0/error").and_then(Value::as_str);
        assert_eq!(error, Some("port 67 is in use"));
        network.refuse(None);
        let (status, body) = put(r#"{"address": "10.1.0.1/24", "nat": true}"#).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.get("error"), None);
        assert!(network.snapshot().addresses.is_empty());
        Ok(())
    })
}

#[test]
fn networks_belong_to_administrators() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        app.add_project("dev").await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let other = app.user("dev-op", "operator", "dev").await?;
        let lan = json(r#"{"project_id": "prod-core", "address": "10.1.0.1/24", "nat": true}"#)?;
        let uri = "/api/v1/networks/lan1";
        let put =
            async |token: &str, body: Value| app.send(Method::PUT, uri, token, Some(body)).await;

        let (status, _) = put(&operator, lan.clone()).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(network.snapshot().networks.is_empty());
        let (status, body) = put(&app.admin, lan.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.get("active"), Some(&Value::Bool(true)));
        assert!(network.snapshot().networks.contains_key("lan1"));
        for (name, body) in [
            ("wt1", "{}"),
            ("a;b", "{}"),
            ("lan2", r#"{"name": "x"}"#),
            ("lan2", r#"{"address": "10.1.0.0/24"}"#),
            (
                "lan2",
                r#"{"segment": {"type": "uplink", "interface": "a b"}}"#,
            ),
        ] {
            let uri = format!("/api/v1/networks/{name}");
            let (status, _) = app
                .send(Method::PUT, &uri, &app.admin, Some(json(body)?))
                .await?;
            assert!(status.is_client_error(), "{name} {body}");
        }

        // Only seen by those who can use it.
        for (token, count) in [(&operator, 1), (&other, 0), (&app.admin, 1)] {
            let (_, body) = app
                .send(Method::GET, "/api/v1/networks", token, None)
                .await?;
            assert_eq!(body.as_array().map(Vec::len), Some(count));
        }

        let spec = vm(200, "lan1", "{}")?;
        let (status, body) = app
            .send(Method::POST, "/api/v1/workloads", &operator, Some(spec))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::CONFLICT);

        // The host has the last word, and nothing changes without it.
        network.refuse(Some("no such device"));
        let (status, body) = put(&app.admin, json("{}")?).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(text(&body, "error"), "no such device");
        let stored = app.state.store.list_networks()?;
        assert!(stored.len() == 1 && stored[0].nat);
        let (_, body) = app
            .send(Method::GET, "/api/v1/networks", &operator, None)
            .await?;
        assert_eq!(body.pointer("/0/active"), Some(&Value::Bool(false)));
        assert_eq!(body.pointer("/0/error"), None, "a detail of the host");
        network.refuse(None);
        app.state.apply_networks(true).await?;
        let (_, body) = app
            .send(Method::GET, "/api/v1/networks", &operator, None)
            .await?;
        assert_eq!(body.pointer("/0/active"), Some(&Value::Bool(true)));

        app.send(Method::DELETE, "/api/v1/workloads/200", &operator, None)
            .await?;
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(network.snapshot().networks.is_empty());
        let trail = app.audit_trail().await?;
        for (action, outcome) in [
            ("network.apply", "denied"),
            ("network.apply", "succeeded"),
            ("network.apply", "failed"),
            ("network.delete", "succeeded"),
        ] {
            assert!(has_event(&trail, action, outcome), "{action} {outcome}");
        }
        Ok(())
    })
}

const FIREWALL: &str = r#"{"inbound": "drop", "outbound": "accept", "rules": [
    {"direction": "in", "action": "accept", "protocol": "tcp", "ports": ["22", "80-90"]}]}"#;

#[test]
fn firewalls_follow_their_workloads() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let status_of = |vmid| {
            let workloads = network.snapshot().firewall.into_iter();
            let mut workloads = workloads.filter(|workload| workload.vmid == vmid);
            workloads.next().map(|workload| workload.status)
        };
        let more = format!(r#"{{"firewall": {FIREWALL}, "auto_start": true}}"#);

        // Without rules nothing may start.
        network.refuse(Some("broken"));
        let create = async || {
            let spec = vm(200, "vmbr0", &more)?;
            app.send(Method::POST, "/api/v1/workloads", &operator, Some(spec))
                .await
        };
        let (status, _) = create().await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(app.state.store.get_workload(200)?.is_none());
        assert_eq!(app.state.hypervisor.runtime_state(200).await?, None);
        network.refuse(None);
        let (status, body) = create().await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        // They were in effect before the start.
        assert_eq!(status_of(200), Some(WorkloadStatus::Stopped));

        let uri = "/api/v1/workloads/200/firewall";
        let wrong = r#"{"inbound": "drop", "outbound": "accept", "rules": [
            {"direction": "in", "action": "accept", "ports": ["22"]}]}"#;
        let (status, _) = app
            .send(Method::PUT, uri, &operator, Some(json(wrong)?))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let open = r#"{"inbound": "accept", "outbound": "accept"}"#;
        network.refuse(Some("broken"));
        let (status, _) = app
            .send(Method::PUT, uri, &operator, Some(json(open)?))
            .await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let policy = app.workload(200)?.network_policy;
        assert_eq!(policy.firewall.map(|f| f.rules.len()), Some(1));
        network.refuse(None);

        // A new network card is known before it exists.
        let nic = r#"{"type": "nic", "network": {"mode": "bridge", "bridge": "vmbr0"}}"#;
        let (status, body) = app
            .send(
                Method::POST,
                "/api/v1/workloads/200/devices",
                &operator,
                Some(json(nic)?),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let ports = network.snapshot().firewall;
        let ports = ports.iter().find(|workload| workload.vmid == 200);
        assert_eq!(ports.map(|w| w.network_ports().count()), Some(2));

        app.post("/api/v1/workloads/200/isolate", &operator).await?;
        assert_eq!(status_of(200), Some(WorkloadStatus::Isolated));
        let (status, _) = app.send(Method::DELETE, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::CONFLICT, "changed while isolated");
        app.post("/api/v1/workloads/200/unisolate", &operator)
            .await?;
        assert_eq!(status_of(200), Some(WorkloadStatus::Stopped));

        let (status, body) = app.send(Method::DELETE, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.pointer("/network_policy/firewall"), None);
        app.send(Method::DELETE, "/api/v1/workloads/200", &operator, None)
            .await?;
        assert_eq!(status_of(200), None);
        Ok(())
    })
}

#[test]
fn hosts_without_networking_do_not_start_unprotected_workloads() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let more = format!(r#"{{"firewall": {FIREWALL}}}"#);
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/workloads",
                &app.admin,
                Some(vm(200, "vmbr0", &more)?),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(app.state.store.get_workload(200)?.is_none());
        for (method, uri) in [
            (Method::GET, "/api/v1/wireguard"),
            (Method::GET, "/api/v1/tailscale"),
            (Method::GET, "/api/v1/proxy/routes"),
            (Method::DELETE, "/api/v1/tailscale"),
        ] {
            let (status, _) = app.send(method, uri, &app.admin, None).await?;
            // No tunnels are no problem.
            let is_empty_list = uri.ends_with("wireguard") && status == StatusCode::OK;
            assert!(
                is_empty_list || status == StatusCode::NOT_IMPLEMENTED,
                "{uri}"
            );
        }
        Ok(())
    })
}

#[test]
fn traffic_control_is_for_administrators() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        for vmid in [200, 201, 202] {
            let (status, body) = app
                .send(
                    Method::POST,
                    "/api/v1/workloads",
                    &operator,
                    Some(vm(vmid, "vmbr0", "{}")?),
                )
                .await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        }
        let put = async |vmid: u32, token: &str, body: &str| {
            let uri = format!("/api/v1/workloads/{vmid}/traffic");
            app.send(Method::PUT, &uri, token, Some(json(body)?)).await
        };
        let limit = r#"{"inbound_mbit": 100}"#;
        assert_eq!(put(200, &operator, limit).await?.0, StatusCode::FORBIDDEN);
        let to = |vmid| format!(r#"{{"mirror_to": {{"vmid": {vmid}, "nic": "net0"}}}}"#);
        let (status, body) = put(200, &app.admin, &to(201)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = body.pointer("/network_policy/traffic/mirror_to/workload_id");
        let receiver = app.workload(201)?.id.to_string();
        assert_eq!(id.and_then(Value::as_str), Some(receiver.as_str()));
        assert_eq!(network.snapshot().traffic.len(), 4);
        for (vmid, body, expected) in [
            (201, to(202), StatusCode::CONFLICT),
            (202, to(200), StatusCode::CONFLICT),
            (202, to(999), StatusCode::BAD_REQUEST),
            (202, to(100), StatusCode::BAD_REQUEST),
            (202, to(202), StatusCode::BAD_REQUEST),
            (
                202,
                r#"{"inbound_mbit": 0}"#.to_owned(),
                StatusCode::BAD_REQUEST,
            ),
            (201, limit.to_owned(), StatusCode::OK),
            (200, "{}".to_owned(), StatusCode::OK),
            (201, to(202), StatusCode::OK),
        ] {
            let (status, answer) = put(vmid, &app.admin, &body).await?;
            assert_eq!(status, expected, "{vmid} {body} {answer}");
        }
        assert!(app.workload(200)?.network_policy.is_empty());
        Ok(())
    })
}

fn flow(vmid: u32, port: u16) -> FlowEvent {
    FlowEvent {
        timestamp_utc: "2026-01-01T00:00:00Z".to_owned(),
        vmid,
        direction: FlowDirection::In,
        verdict: FlowVerdict::Drop,
        protocol: "tcp".to_owned(),
        source: None,
        source_port: None,
        destination: None,
        destination_port: Some(port),
    }
}

#[test]
fn flows_are_only_shown_to_their_project() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        app.add_project("dev").await?;
        let viewer = app.user("viewer", "read_only", "prod-core").await?;
        let other = app.user("dev-op", "operator", "dev").await?;
        let state = app.state.clone();
        let collector = tokio::spawn(async move { state.collect_flows().await });
        let addr = serve(&app).await?;
        let mut stream = connect(addr, "?flows=true", Some(&viewer)).await?;
        let mut quiet = connect(addr, "", Some(&viewer)).await?;
        let mut foreign = connect(addr, "?flows=true", Some(&other)).await?;
        for stream in [&mut stream, &mut quiet, &mut foreign] {
            next_event(stream).await?.ok_or("closed early")?;
        }
        // The collector may not listen yet.
        let list = async |token: &str, query: &str| {
            let uri = format!("/api/v1/network/flows{query}");
            app.send(Method::GET, &uri, token, None).await
        };
        for port in 1.. {
            network.report_flow(flow(100, port));
            network.report_flow(flow(555, port));
            tokio::time::sleep(Duration::from_millis(20)).await;
            if list(&viewer, "")
                .await?
                .1
                .as_array()
                .is_some_and(|f| f.len() > 1)
            {
                break;
            }
            assert!(port < 500, "no flow arrives");
        }
        let (_, body) = list(&viewer, "?limit=1&vmid=100").await?;
        assert_eq!(body.as_array().map(Vec::len), Some(1));
        assert_eq!(
            body.pointer("/0/project_id"),
            Some(&Value::from("prod-core"))
        );
        for (token, query) in [
            (&viewer, "?vmid=555"),
            (&app.admin, "?vmid=555"),
            (&other, ""),
        ] {
            assert_eq!(list(token, query).await?.1, Value::Array(Vec::new()));
        }
        let event = next_event(&mut stream).await?.ok_or("closed early")?;
        assert_eq!(text(&event, "type"), "flow_observed");
        assert_eq!(event.pointer("/flow/vmid"), Some(&Value::from(100)));
        for stream in [&mut quiet, &mut foreign] {
            let wait = tokio::time::timeout(Duration::from_millis(200), next_event(stream));
            assert!(wait.await.is_err(), "an unexpected event");
        }
        collector.abort();
        Ok(())
    })
}

#[test]
fn private_keys_of_tunnels_stay_on_the_host() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let uri = "/api/v1/wireguard/mesh1";
        let (_, peer) = generate_tunnel_keys();
        let body = |port: u16| {
            json(&format!(
                r#"{{"address": "10.9.0.1/24", "listen_port": {port}, "peers": [{{
                "name": "b", "public_key": "{peer}", "endpoint": "192.0.2.1:51820",
                "allowed_ips": ["10.9.0.2/32"]}}]}}"#
            ))
        };
        let put =
            async |token: &str, port| app.send(Method::PUT, uri, token, Some(body(port)?)).await;
        assert_eq!(put(&operator, 51820).await?.0, StatusCode::FORBIDDEN);
        network.refuse(Some("no wireguard"));
        assert_eq!(put(&app.admin, 51820).await?.0, StatusCode::CONFLICT);
        network.refuse(None);
        assert!(
            app.state.store.host_secret("tunnel/mesh1")?.is_none() || {
                // Taking it back also failed, and so the administrator can see and delete it.
                app.state.store.list_tunnels()?.len() == 1
            }
        );
        let (status, created) = put(&app.admin, 51820).await?;
        assert_eq!(status, StatusCode::OK, "{created}");
        let secret = app.state.store.host_secret("tunnel/mesh1")?;
        let secret = String::from_utf8(secret.ok_or("no key")?.to_vec())?;
        assert_eq!(secret.len(), 44);
        let (status, changed) = put(&app.admin, 51821).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&created, "public_key"), text(&changed, "public_key"));
        let (_, listed) = app
            .send(Method::GET, "/api/v1/wireguard", &app.admin, None)
            .await?;
        for answer in [&created, &changed, &listed] {
            assert!(!answer.to_string().contains(&secret));
        }
        assert_eq!(listed.pointer("/0/status/0/name"), Some(&Value::from("b")));
        let (status, _) = app
            .send(Method::GET, "/api/v1/wireguard", &operator, None)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(app.state.store.host_secret("tunnel/mesh1")?.is_none());
        assert!(network.snapshot().tunnels.is_empty());
        Ok(())
    })
}

#[test]
fn the_host_joins_and_leaves_a_tailnet() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let uri = "/api/v1/tailscale";
        let key = "tskey-auth-0123456789";
        let with_key = format!(r#"{{"hostname": "node1", "auth_key": "{key}"}}"#);
        for (token, body, expected) in [
            (&operator, with_key.as_str(), StatusCode::FORBIDDEN),
            (&app.admin, "{}", StatusCode::CONFLICT),
            (
                &app.admin,
                r#"{"hostname": "a b"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (&app.admin, with_key.as_str(), StatusCode::OK),
            // Members can change their settings without a key.
            (&app.admin, r#"{"ssh": true}"#, StatusCode::OK),
        ] {
            let (status, answer) = app.send(Method::PUT, uri, token, Some(json(body)?)).await?;
            assert_eq!(status, expected, "{body} {answer}");
            assert!(!answer.to_string().contains(key));
        }
        assert!(
            network
                .snapshot()
                .tailnet
                .is_some_and(|settings| settings.ssh)
        );
        let (_, body) = app.send(Method::GET, uri, &app.admin, None).await?;
        assert_eq!(text(&body, "state"), "Running");
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(network.snapshot().tailnet.is_none());
        Ok(())
    })
}

async fn upstream() -> Result<SocketAddr, TestError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let answer = |headers: HeaderMap| async move { format!("{headers:?}") };
    let router = Router::new().route("/hello", get(answer));
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(address)
}

#[test]
fn routes_lead_through_the_proxy_to_workloads() -> TestResult {
    run_async(async {
        let (app, network) = start().await?;
        app.add_project("dev").await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let other = app.user("dev-op", "operator", "dev").await?;
        let port = upstream().await?.port();
        let uri = "/api/v1/proxy/routes";
        let create = async |token: &str, more: &str| {
            let body = json(&format!(r#"{{"vmid": 100, "port": {port}, {more}}}"#))?;
            app.send(Method::POST, uri, token, Some(body)).await
        };
        let own = r#""domain": "www.example.com""#;
        let local = r#""domain": "app.example.com", "target_address": "127.0.0.1""#;
        let tailnet = r#""tailnet": {"port": 443}, "target_address": "127.0.0.1""#;
        for (token, more, expected) in [
            (&other, own, StatusCode::NOT_FOUND),
            (&operator, local, StatusCode::FORBIDDEN),
            (&operator, tailnet, StatusCode::FORBIDDEN),
            (&operator, r#""domain": "WWW""#, StatusCode::BAD_REQUEST),
            (
                &operator,
                r#""domain": "www.example.com", "https": true"#,
                StatusCode::NOT_IMPLEMENTED,
            ),
            (&operator, own, StatusCode::CREATED),
            (&operator, own, StatusCode::CONFLICT),
            (&app.admin, local, StatusCode::CREATED),
            (&app.admin, tailnet, StatusCode::CREATED),
        ] {
            let (status, body) = create(token, more).await?;
            assert_eq!(status, expected, "{more} {body}");
        }
        let served = network.snapshot().served;
        assert_eq!(served.len(), 1);
        let (_, body) = app.send(Method::GET, uri, &other, None).await?;
        assert_eq!(body, Value::Array(Vec::new()));

        let proxy = app.state.proxy.clone().ok_or("no proxy")?;
        let http = proxy.http_address().ok_or("no address")?;
        let client = reqwest::Client::new();
        let fetch = async |domain: &str| {
            let request = client
                .get(format!("http://{http}/hello"))
                .header("host", domain);
            let response = request.send().await?;
            Ok::<_, TestError>((response.status().as_u16(), response.text().await?))
        };
        let (status, body) = fetch("app.example.com").await?;
        assert_eq!(status, 200);
        assert!(body.contains("x-forwarded-for"), "{body}");
        // VM 100 has no network card on a bridge, whatever address it is said to have.
        assert_eq!(fetch("www.example.com").await?.0, 503);
        assert_eq!(fetch("other.example.com").await?.0, 404);
        let through_tailnet = client
            .get(format!("{}/hello", served[0].target))
            .send()
            .await?;
        assert_eq!(through_tailnet.status().as_u16(), 200);

        app.post("/api/v1/workloads/100/stop", &operator).await?;
        tokio::time::timeout(Duration::from_secs(5), app.state.routes_changed()).await?;
        app.state.refresh_routes().await?;
        assert_eq!(fetch("app.example.com").await?.0, 503);

        let (_, routes) = app.send(Method::GET, uri, &operator, None).await?;
        let routes = routes.as_array().ok_or("no list")?;
        assert_eq!(routes.len(), 3);
        let first = format!("{uri}/{}", text(&routes[0], "id"));
        let (status, _) = app.send(Method::DELETE, &first, &other, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = app.send(Method::DELETE, &first, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);

        // The rest disappears together with the workload.
        app.send(Method::DELETE, "/api/v1/workloads/100", &operator, None)
            .await?;
        assert!(app.state.store.list_proxy_routes()?.is_empty());
        app.state.refresh_routes().await?;
        assert_eq!(fetch("app.example.com").await?.0, 404);
        assert!(network.snapshot().served.is_empty());
        Ok(())
    })
}
