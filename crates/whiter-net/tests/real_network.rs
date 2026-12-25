//! Changes the networking of the kernel. Needs root, `ip`, `bridge`, `tc`, `nft`, `wg`, `ping`,
//! and Python, and a network namespace for every test, because rules are always replaced as a
//! whole:
//!
//! ```text
//! ip netns add test && ip netns exec test ./real_network --ignored firewall
//! ```

#![cfg(target_os = "linux")]

use std::net::IpAddr;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, Firewall, FirewallProtocol, FirewallRule, FlowDirection, FlowEvent,
    FlowLog, FlowVerdict, IpPrefix, MemorySpec, MemoryUnit, MirrorTarget, Network, NetworkBackend,
    NicNetwork, NicSpec, Segment, TrafficControl, Tunnel, TunnelPeer, VmConfig, Workload,
    WorkloadKind, WorkloadStatus, generate_tunnel_keys,
};
use whiter_net::bridge::port_name;
use whiter_net::{AllowedBridges, LinuxNetworkBackend};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn block_on(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Runtime::new()?.block_on(test)
}

/// Runs a command that has to succeed, given as words.
fn run(command: &str) -> Result<String, String> {
    let mut words = command.split_whitespace();
    let output = Command::new(words.next().unwrap_or_default())
        .args(words)
        .output()
        .map_err(|err| format!("{command}: {err}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{command}: {error}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Another computer: a network namespace, whose interface `eth0` is connected to a port here.
struct Computer {
    namespace: String,
    servers: Vec<Child>,
}

impl Computer {
    fn new(port: &str) -> Result<Self, String> {
        let namespace = format!("wn-{}-{port}", std::process::id());
        run(&format!("ip netns add {namespace}"))?;
        let computer = Self {
            namespace,
            servers: Vec::new(),
        };
        let namespace = &computer.namespace;
        run(&format!(
            "ip link add name {port} type veth peer name eth0 netns {namespace}"
        ))?;
        run(&format!("ip link set {port} up"))?;
        computer.run("ip link set lo up")?;
        computer.run("ip link set eth0 up")?;
        Ok(computer)
    }

    /// Network card of a workload with an address, using the host as its router.
    fn guest(workload: &Workload, bridge: &str, address: &str) -> Result<Self, String> {
        let port = port_name(workload.vmid, "net0");
        let computer = Self::new(&port)?;
        run(&format!("ip link set {port} master {bridge}"))?;
        let mac = workload.network_ports().next().map(|port| port.mac);
        computer.run(&format!(
            "ip link set eth0 address {}",
            mac.unwrap_or_default()
        ))?;
        computer.run(&format!("ip address add {address}/24 dev eth0"))?;
        Ok(computer)
    }

    fn run(&self, command: &str) -> Result<String, String> {
        run(&format!("ip netns exec {} {command}", self.namespace))
    }

    fn reaches(&self, address: &str) -> bool {
        self.run(&format!("ping -c1 -W1 {address}")).is_ok()
    }

    fn python(&self, program: &str) -> Command {
        let mut command = Command::new("ip");
        command.args(["netns", "exec", &self.namespace, "python3", "-c", program]);
        command
    }

    /// Answers every connection with its address, and then with data until the other side leaves.
    fn serve(&mut self, port: u16) -> TestResult {
        let program = format!(
            "import socket, threading\n\
             server = socket.create_server(('', {port}))\n\
             def answer(connection, address):\n\
            \x20   connection.sendall((address[0] + '\\n').encode())\n\
            \x20   try:\n\
            \x20       while connection.send(bytes(65536)): pass\n\
            \x20   except OSError: pass\n\
             print('ready', flush=True)\n\
             while True: threading.Thread(target=answer, args=server.accept(), daemon=True).start()"
        );
        let mut child = self.python(&program).stdout(Stdio::piped()).spawn()?;
        let mut ready = [0; 5];
        if let Some(stdout) = &mut child.stdout {
            std::io::Read::read_exact(stdout, &mut ready)?;
        }
        self.servers.push(child);
        Ok(())
    }

    /// Address the server sees, if it can be reached.
    fn connect(&self, address: &str, port: u16) -> Option<String> {
        let program = format!(
            "import socket\n\
             print(socket.create_connection(('{address}', {port}), 1.5).makefile().readline())"
        );
        let output = self.python(&program).stderr(Stdio::null()).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Speed of a download in Mbit/s.
    fn download(&self, address: &str, port: u16) -> Result<f64, Box<dyn std::error::Error>> {
        let program = format!(
            "import socket, time\n\
             c = socket.create_connection(('{address}', {port}), 5)\n\
             total, start = 0, time.time()\n\
             while time.time() - start < 3: total += len(c.recv(1 << 20))\n\
             print(total * 8 / 1e6 / (time.time() - start))"
        );
        let output = self.python(&program).output()?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().parse()?)
    }

    fn received_packets(&self) -> Result<u64, Box<dyn std::error::Error>> {
        let count = self.run("cat /sys/class/net/eth0/statistics/rx_packets")?;
        Ok(count.trim().parse()?)
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        for server in &mut self.servers {
            let _ = server.kill();
            let _ = server.wait();
        }
        let _ = run(&format!("ip netns delete {}", self.namespace));
    }
}

fn vm(vmid: u32, bridge: &str) -> Workload {
    Workload {
        id: Uuid::new_v4(),
        vmid,
        project_id: "test".to_owned(),
        name: "vm".to_owned(),
        kind: WorkloadKind::KvmVm,
        status: WorkloadStatus::Running,
        node: "node".to_owned(),
        vcpus: 1,
        memory: MemorySpec {
            value: 1,
            unit: MemoryUnit::Gb,
        },
        ip_address: None,
        tailscale_dns: None,
        shielded_vtpm: false,
        vm: Some(VmConfig {
            nics: vec![NicSpec {
                id: "net0".to_owned(),
                mac: format!("02:00:00:00:00:{:02x}", vmid % 256),
                model: Default::default(),
                network: NicNetwork::Bridge {
                    bridge: bridge.to_owned(),
                    vlan: None,
                },
            }],
            ..VmConfig::default()
        }),
        container: None,
        stack: None,
        network_policy: Default::default(),
        migration: None,
        revision: 1,
    }
}

fn network(name: &str, address: Option<&str>, segment: Segment) -> CoreResult<Network> {
    Ok(Network {
        name: name.to_owned(),
        project_id: None,
        description: String::new(),
        segment,
        vlan_aware: false,
        address: address.map(str::parse).transpose()?,
        nat: false,
        mtu: None,
    })
}

async fn backend() -> CoreResult<LinuxNetworkBackend> {
    // Everything is only allowed to happen in a namespace of its own.
    if run("ip -j route show")
        .map_err(CoreError::Hypervisor)?
        .trim()
        != "[]"
    {
        return Err(CoreError::Hypervisor(
            "run this in an empty network namespace".to_owned(),
        ));
    }
    let reserved = vec!["10.128.0.0/12".parse()?];
    LinuxNetworkBackend::new(Arc::new(AllowedBridges::default()), reserved).await
}

#[test]
#[ignore = "changes the network"]
fn networks_connect_and_separate() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let mut lan = network("lan1", Some("10.71.0.1/24"), Segment::Internal)?;
        lan.nat = true;
        let silent = network("lan2", None, Segment::Internal)?;
        let routed = network("lan3", Some("10.73.0.1/24"), Segment::Internal)?;
        let networks = [lan.clone(), silent, routed];
        for network in &networks {
            backend.apply_network(network).await?;
        }
        backend.apply_firewall(&networks, &[]).await?;

        let a = Computer::guest(&vm(100, "lan1"), "lan1", "10.71.0.100")?;
        let b = Computer::guest(&vm(101, "lan1"), "lan1", "10.71.0.101")?;
        let c = Computer::guest(&vm(102, "lan2"), "lan2", "10.71.0.102")?;
        let mut d = Computer::guest(&vm(103, "lan3"), "lan3", "10.73.0.103")?;
        d.serve(80)?;
        a.run("ip route add default via 10.71.0.1")?;
        d.run("ip route add default via 10.73.0.1")?;
        assert!(a.reaches("10.71.0.101") && b.reaches("10.71.0.1"));
        assert!(!c.reaches("10.71.0.100"), "networks are not separated");
        assert!(!c.reaches("10.71.0.1"), "the host answers for lan1 in lan2");
        // Guessing the address of the bridge does not help.
        let mac = run("cat /sys/class/net/lan2/address")?;
        c.run(&format!(
            "ip neighbor replace 10.71.0.1 lladdr {} dev eth0",
            mac.trim()
        ))?;
        assert!(!c.reaches("10.71.0.1"), "the host accepts packets in lan2");
        assert!(d.reaches("10.73.0.1"));
        assert_eq!(
            a.connect("10.73.0.103", 80),
            None,
            "routed between networks"
        );

        // The outside world does not know about lan1.
        let mut world = Computer::new("ext0")?;
        run("ip address add 192.0.2.1/24 dev ext0")?;
        world.run("ip address add 192.0.2.9/24 dev eth0")?;
        world.serve(80)?;
        assert_eq!(a.connect("192.0.2.9", 80).as_deref(), Some("192.0.2.1"));
        world.run("ip route add 10.71.0.0/16 via 192.0.2.1")?;
        world.run("ip route add 10.73.0.0/16 via 192.0.2.1")?;
        assert!(!world.reaches("10.71.0.100"), "nat lets connections in");
        assert!(world.reaches("10.73.0.103"), "lan3 is not routed");

        assert!(
            backend
                .is_neighbor("10.71.0.100".parse()?, &["02:00:00:00:00:64"])
                .await?
        );
        assert!(
            !backend
                .is_neighbor("10.71.0.100".parse()?, &["02:00:00:00:00:65"])
                .await?
        );
        assert!(
            !backend
                .is_neighbor("10.71.0.77".parse()?, &["02:00:00:00:00:64"])
                .await?
        );
        assert!(!backend.is_neighbor("192.0.2.200".parse()?, &[]).await?);

        // Changes do not interrupt anything, and nothing happens without a change.
        let index = run("cat /sys/class/net/lan1/ifindex")?;
        backend.apply_network(&lan).await?;
        lan.address = Some("10.71.0.2/24".parse()?);
        backend.apply_network(&lan).await?;
        assert_eq!(run("cat /sys/class/net/lan1/ifindex")?, index);
        assert!(a.reaches("10.71.0.2") && !a.reaches("10.71.0.1"));

        let refused = [
            network("lan4", Some("10.71.0.9/16"), Segment::Internal)?,
            network("lan4", Some("192.0.2.77/28"), Segment::Internal)?,
            network("lan4", Some("10.130.0.1/24"), Segment::Internal)?,
            network("ext0", None, Segment::Internal)?,
            network(
                "lan4",
                None,
                Segment::Uplink {
                    interface: "ext0".to_owned(),
                },
            )?,
            network(
                "lan4",
                None,
                Segment::Uplink {
                    interface: "missing".to_owned(),
                },
            )?,
        ];
        for network in refused {
            let result = backend.apply_network(&network).await;
            assert!(matches!(result, Err(CoreError::Conflict(_))), "{result:?}");
        }
        assert!(run("ip link show lan4").is_err());
        backend.remove_network("ext0").await?;
        assert!(
            world.reaches("192.0.2.1"),
            "a foreign interface was removed"
        );
        assert!(
            backend.remove_network("lan1").await.is_err(),
            "still in use"
        );
        drop((a, b));
        // The kernel removes the ports a moment later.
        tokio::time::sleep(Duration::from_millis(500)).await;
        backend.remove_network("lan1").await?;
        backend.remove_network("lan1").await?;
        assert!(run("ip link show lan1").is_err());
        Ok(())
    })
}

#[test]
#[ignore = "changes the network"]
fn segments_reach_the_outside() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let outside = Computer::new("ext0")?;
        outside.run("ip address add 10.72.0.9/24 dev eth0")?;
        outside.run("ip link add link eth0 name v20 type vlan id 20")?;
        outside.run("ip address add 10.72.20.9/24 dev v20")?;
        outside.run("ip link set v20 up")?;
        let uplink = Segment::Uplink {
            interface: "ext0".to_owned(),
        };
        let vlan = Segment::Vlan {
            interface: "ext0".to_owned(),
            vlan: 20,
        };

        let mut lan = network("lan1", Some("10.72.0.1/24"), uplink)?;
        backend.apply_network(&lan).await?;
        let guest = Computer::guest(&vm(100, "lan1"), "lan1", "10.72.0.100")?;
        assert!(guest.reaches("10.72.0.9") && outside.reaches("10.72.0.1"));

        // A trunk with one VLAN for this guest.
        lan.vlan_aware = true;
        backend.apply_network(&lan).await?;
        run("bridge vlan del dev wt64n0 vid 1")?;
        run("bridge vlan add dev wt64n0 vid 20 pvid untagged")?;
        assert!(!guest.reaches("10.72.0.9"));
        guest.run("ip address add 10.72.20.100/24 dev eth0")?;
        assert!(guest.reaches("10.72.20.9"));

        // The same VLAN as a network of its own. The card goes back to the host.
        lan.vlan_aware = false;
        lan.segment = vlan;
        lan.address = None;
        backend.apply_network(&lan).await?;
        assert!(guest.reaches("10.72.20.9") && !guest.reaches("10.72.0.9"));
        assert!(run("cat /sys/class/net/ext0/master/ifindex").is_err());
        assert!(!outside.reaches("10.72.0.1"));

        lan.segment = Segment::Internal;
        backend.apply_network(&lan).await?;
        assert!(!guest.reaches("10.72.20.9"));
        assert!(!run("ip -br link")?.contains("wu"), "a helper is left");

        // Two hosts, of which the other one is configured by hand.
        run("ip address add 192.0.2.1/24 dev ext0")?;
        outside.run("ip address add 192.0.2.2/24 dev eth0")?;
        outside.run(
            "ip link add vx type vxlan id 7000 local 192.0.2.2 remote 192.0.2.1 dstport 4789",
        )?;
        outside.run("ip address add 10.72.70.9/24 dev vx")?;
        outside.run("ip link set vx up")?;
        lan.segment = Segment::Vxlan {
            vni: 7000,
            local: "192.0.2.1".parse()?,
            peers: vec!["192.0.2.3".parse()?, "192.0.2.2".parse()?],
            port: 4789,
        };
        backend.apply_network(&lan).await?;
        guest.run("ip address add 10.72.70.100/24 dev eth0")?;
        assert!(guest.reaches("10.72.70.9"));
        assert_eq!(run("cat /sys/class/net/lan1/mtu")?.trim(), "1450");
        let links = run("ip -br link")?;
        backend.apply_network(&lan).await?;
        assert_eq!(run("ip -br link")?, links, "replaced without a change");

        lan.segment = Segment::Vxlan {
            vni: 7000,
            local: "192.0.2.77".parse()?,
            peers: vec!["192.0.2.2".parse()?],
            port: 4789,
        };
        assert!(backend.apply_network(&lan).await.is_err());
        assert!(guest.reaches("10.72.70.9"), "a refused change broke it");
        drop(guest);
        tokio::time::sleep(Duration::from_millis(500)).await;
        backend.remove_network("lan1").await?;
        let links = run("ip -br link")?;
        assert!(!links.contains("wu") && !links.contains("lan1"), "{links}");
        Ok(())
    })
}

fn rule(direction: FlowDirection, port: &str) -> CoreResult<FirewallRule> {
    Ok(FirewallRule {
        direction,
        action: FlowVerdict::Accept,
        protocol: FirewallProtocol::Tcp,
        ports: vec![port.parse()?],
        remotes: Vec::new(),
        enabled: true,
        comment: String::new(),
    })
}

/// First event that `is_wanted`, if there is one soon.
async fn next_flow(
    flows: &mut tokio::sync::broadcast::Receiver<FlowEvent>,
    is_wanted: impl Fn(&FlowEvent) -> bool,
) -> Option<FlowEvent> {
    let wait = async {
        loop {
            match flows.recv().await {
                Ok(event) if is_wanted(&event) => return Some(event),
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .ok()
        .flatten()
}

#[test]
#[ignore = "changes the network"]
fn firewall_filters_and_reports() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let mut flows = backend.flows();
        let networks = [network("lan1", Some("10.71.0.1/24"), Segment::Internal)?];
        backend.apply_network(&networks[0]).await?;
        let mut a = vm(100, "lan1");
        a.network_policy.firewall = Some(Firewall {
            inbound: FlowVerdict::Drop,
            outbound: FlowVerdict::Drop,
            rules: vec![
                rule(FlowDirection::In, "80")?,
                rule(FlowDirection::Out, "8080-8081")?,
            ],
            log: FlowLog::All,
            mac_filter: true,
            addresses: vec!["10.71.0.100".parse()?],
        });
        let mut b = vm(101, "lan1");
        b.network_policy.firewall = Some(Firewall {
            inbound: FlowVerdict::Drop,
            outbound: FlowVerdict::Accept,
            rules: vec![FirewallRule {
                remotes: vec!["10.71.0.0/24".parse()?],
                ..rule(FlowDirection::In, "8080")?
            }],
            log: FlowLog::Dropped,
            mac_filter: true,
            addresses: Vec::new(),
        });
        // Before the interfaces exist, as when a workload is started.
        let mut workloads = vec![a.clone(), b.clone()];
        backend.apply_firewall(&networks, &workloads).await?;
        let mut guest_a = Computer::guest(&a, "lan1", "10.71.0.100")?;
        let mut guest_b = Computer::guest(&b, "lan1", "10.71.0.101")?;
        let mut other = Computer::guest(&vm(102, "lan1"), "lan1", "10.71.0.102")?;
        for port in [80, 81] {
            guest_a.serve(port)?;
        }
        for port in [8080, 8081] {
            guest_b.serve(port)?;
            other.serve(port)?;
        }
        assert!(other.connect("10.71.0.100", 80).is_some());
        assert!(guest_b.connect("10.71.0.100", 80).is_some());
        assert_eq!(other.connect("10.71.0.100", 81), None);
        assert!(guest_a.connect("10.71.0.102", 8080).is_some());
        assert!(guest_a.connect("10.71.0.102", 8081).is_some());
        // Allowed by the rules of one, but not of the other.
        assert!(guest_a.connect("10.71.0.101", 8080).is_some());
        assert_eq!(guest_a.connect("10.71.0.101", 8081), None);
        assert!(!guest_a.reaches("10.71.0.102") && !other.reaches("10.71.0.100"));

        let dropped = next_flow(&mut flows, |flow| {
            flow.vmid == 100
                && flow.verdict == FlowVerdict::Drop
                && flow.destination_port == Some(81)
        });
        let dropped = dropped.await.ok_or("no dropped connection was reported")?;
        assert_eq!(dropped.direction, FlowDirection::In);
        assert_eq!(dropped.protocol, "tcp");
        assert_eq!(dropped.source, Some("10.71.0.102".parse()?));
        assert_eq!(dropped.destination, Some("10.71.0.100".parse()?));
        guest_a.connect("10.71.0.102", 8080);
        let accepted = next_flow(&mut flows, |flow| {
            flow.vmid == 100 && flow.verdict == FlowVerdict::Accept
        });
        let accepted = accepted
            .await
            .ok_or("no accepted connection was reported")?;
        assert_eq!(accepted.direction, FlowDirection::Out);

        // Somebody else's address.
        guest_a.run("ip address add 10.71.0.55/24 dev eth0")?;
        guest_a.run("ip route change 10.71.0.0/24 dev eth0 src 10.71.0.55")?;
        assert_eq!(guest_a.connect("10.71.0.102", 8080), None);
        guest_a.run("ip route change 10.71.0.0/24 dev eth0 src 10.71.0.100")?;
        assert!(guest_a.connect("10.71.0.102", 8080).is_some());
        guest_b.run("ip link set eth0 address 02:00:00:00:00:99")?;
        assert_eq!(guest_b.connect("10.71.0.100", 80), None);
        guest_b.run("ip link set eth0 address 02:00:00:00:00:65")?;
        assert!(guest_b.connect("10.71.0.100", 80).is_some());

        // The rules are replaced from time to time, which nobody may notice.
        let reapply = async {
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                backend.apply_firewall(&networks, &workloads).await?;
            }
            CoreResult::Ok(())
        };
        let download = std::thread::scope(|scope| {
            let transfer = scope.spawn(|| {
                let speed = other.download("10.71.0.100", 80);
                speed.map_err(|err| err.to_string())
            });
            let applied =
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(reapply));
            (applied, transfer.join())
        });
        download.0?;
        let speed = download.1.map_err(|_| "the transfer panicked")??;
        assert!(speed > 100.0, "{speed} Mbit/s while the rules are replaced");

        // Isolation wins over all rules and existing connections, with and without a firewall.
        for workload in &mut workloads {
            workload.status = WorkloadStatus::Isolated;
        }
        workloads[1].network_policy.firewall = None;
        backend.apply_firewall(&networks, &workloads).await?;
        assert_eq!(other.connect("10.71.0.100", 80), None);
        assert_eq!(other.connect("10.71.0.101", 8080), None);
        assert_eq!(guest_b.connect("10.71.0.102", 8080), None);
        assert!(other.reaches("10.71.0.1"), "others are affected");

        // Without a policy everything is as if nothing had ever happened.
        backend
            .apply_firewall(&networks, &[vm(100, "lan1")])
            .await?;
        assert!(other.connect("10.71.0.100", 81).is_some());
        assert!(!run("nft list ruleset")?.contains("table bridge"));
        Ok(())
    })
}

#[test]
#[ignore = "changes the network"]
fn a_large_ruleset_is_applied_quickly() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let mut rules = Vec::new();
        for port in 1..=200u16 {
            rules.push(FirewallRule {
                remotes: vec![IpPrefix {
                    address: IpAddr::from([10, 0, 0, u8::try_from(port)?]),
                    length: 32,
                }],
                ..rule(FlowDirection::In, &port.to_string())?
            });
        }
        let workloads: Vec<Workload> = (100..150)
            .map(|vmid| {
                let mut workload = vm(vmid, "lan1");
                workload.network_policy.firewall = Some(Firewall {
                    inbound: FlowVerdict::Drop,
                    outbound: FlowVerdict::Accept,
                    rules: rules.clone(),
                    log: FlowLog::Dropped,
                    mac_filter: true,
                    addresses: Vec::new(),
                });
                workload
            })
            .collect();
        for _ in 0..2 {
            let start = Instant::now();
            backend.apply_firewall(&[], &workloads).await?;
            println!("10000 rules in {:?}", start.elapsed());
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        Ok(())
    })
}

#[test]
#[ignore = "changes the network"]
fn traffic_is_limited_and_mirrored() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let lan = network("lan1", Some("10.71.0.1/24"), Segment::Internal)?;
        backend.apply_network(&lan).await?;
        backend
            .apply_network(&network("lan2", None, Segment::Internal)?)
            .await?;
        let (mut a, b) = (vm(100, "lan1"), vm(101, "lan1"));
        let watcher = vm(102, "lan2");
        let mut guest_a = Computer::guest(&a, "lan1", "10.71.0.100")?;
        let mut guest_b = Computer::guest(&b, "lan1", "10.71.0.101")?;
        guest_a.serve(80)?;
        guest_b.serve(80)?;
        let unlimited = guest_a.download("10.71.0.101", 80)?;
        assert!(unlimited > 1000.0, "{unlimited} Mbit/s without a limit");

        a.network_policy.traffic = Some(TrafficControl {
            inbound_mbit: Some(80),
            outbound_mbit: Some(40),
            mirror_to: Some(MirrorTarget {
                vmid: 102,
                nic: "net0".to_owned(),
                workload_id: Some(watcher.id),
            }),
        });
        let mut workloads = vec![a, b, watcher.clone()];
        backend.apply_traffic(&workloads).await?;
        let speeds = (
            guest_a.download("10.71.0.101", 80)?,
            guest_b.download("10.71.0.100", 80)?,
        );
        println!("{unlimited:.0} Mbit/s without a limit, in and out with limits: {speeds:.0?}");
        assert!((60.0..90.0).contains(&speeds.0), "{speeds:?}");
        assert!((20.0..50.0).contains(&speeds.1), "{speeds:?}");

        // The watcher only appears now, and so gets its copies in the next round.
        let guest_c = Computer::guest(&watcher, "lan2", "10.71.0.102")?;
        assert!(guest_a.reaches("10.71.0.101"));
        let before = guest_c.received_packets()?;
        backend.apply_traffic(&workloads).await?;
        for _ in 0..5 {
            assert!(guest_a.reaches("10.71.0.101"));
        }
        let copied = guest_c.received_packets()? - before;
        assert!((10..40).contains(&copied), "{copied} packets for 5 pings");
        let speed = guest_a.download("10.71.0.101", 80)?;
        assert!((60.0..90.0).contains(&speed), "{speed} with mirroring");

        // The number now belongs to somebody else.
        workloads[2].id = Uuid::new_v4();
        backend.apply_traffic(&workloads).await?;
        let before = guest_c.received_packets()?;
        assert!(guest_a.reaches("10.71.0.101"));
        assert!(guest_c.received_packets()? - before < 3);

        // Also after a restart of the daemon, which knows nothing about the limits.
        let restarted = LinuxNetworkBackend::new(Arc::default(), Vec::new()).await?;
        workloads[0].network_policy.traffic = None;
        restarted.apply_traffic(&workloads).await?;
        assert!(guest_a.download("10.71.0.101", 80)? > 1000.0);
        Ok(())
    })
}

#[test]
#[ignore = "changes the network"]
fn tunnels_connect_hosts() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        let peer = Computer::new("ext0")?;
        run("ip address add 192.0.2.1/24 dev ext0")?;
        peer.run("ip address add 192.0.2.2/24 dev eth0")?;
        let (private, public) = generate_tunnel_keys();
        let (peer_private, peer_public) = generate_tunnel_keys();
        let key_file = std::env::temp_dir().join(format!("wn-{}.key", std::process::id()));
        std::fs::write(&key_file, peer_private.as_bytes())?;
        peer.run("ip link add wg0 type wireguard")?;
        let configured = peer.run(&format!(
            "wg set wg0 listen-port 51821 private-key {} peer {public} allowed-ips 10.75.0.1/32",
            key_file.display()
        ));
        std::fs::remove_file(&key_file)?;
        configured?;
        peer.run("ip address add 10.75.0.2/24 dev wg0")?;
        peer.run("ip address add 10.76.0.1/24 dev lo")?;
        peer.run("ip link set wg0 up")?;

        let mut tunnel = Tunnel {
            name: "mesh".to_owned(),
            node: None,
            address: "10.75.0.1/24".parse()?,
            listen_port: 51820,
            mtu: None,
            public_key: public,
            peers: vec![TunnelPeer {
                name: "other".to_owned(),
                public_key: peer_public,
                endpoint: Some("192.0.2.2:51821".to_owned()),
                allowed_ips: vec!["10.75.0.2/32".parse()?, "10.76.0.0/24".parse()?],
                keepalive_secs: Some(25),
            }],
        };
        backend.apply_tunnel(&tunnel, &private).await?;
        run("ping -c1 -W3 10.75.0.2")?;
        run("ping -c1 -W3 10.76.0.1")?;
        let status = backend.tunnel_status(&tunnel).await?;
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "other");
        assert!(status[0].last_handshake.is_some() && status[0].received_bytes > 0);

        // The connection survives a change, and routes that are no longer wanted disappear.
        tunnel.peers[0].allowed_ips.pop();
        backend.apply_tunnel(&tunnel, &private).await?;
        run("ping -c1 -W1 10.75.0.2")?;
        assert!(run("ping -c1 -W1 10.76.0.1").is_err());
        assert_eq!(
            backend.tunnel_status(&tunnel).await?[0].last_handshake,
            status[0].last_handshake
        );

        tunnel.peers[0].allowed_ips.push("192.0.2.0/25".parse()?);
        let refused = backend.apply_tunnel(&tunnel, &private).await;
        assert!(
            matches!(refused, Err(CoreError::Conflict(_))),
            "{refused:?}"
        );
        backend.remove_tunnel("ext0").await?;
        run("ping -c1 -W1 10.75.0.2")?;
        backend.remove_tunnel("mesh").await?;
        assert!(run("ip link show mesh").is_err());
        Ok(())
    })
}

/// The phone has no interface of its own: its side of the tunnel is inside the program.
#[test]
#[ignore = "changes the network"]
fn a_phone_reaches_the_host_through_its_own_tunnel() -> TestResult {
    block_on(async {
        let backend = backend().await?;
        run("ip link set lo up")?;
        let (private, public) = generate_tunnel_keys();
        let (phone_private, phone_public) = generate_tunnel_keys();
        let mut tunnel = Tunnel {
            name: "mesh".to_owned(),
            node: None,
            address: "10.75.0.1/24".parse()?,
            listen_port: 51820,
            mtu: None,
            public_key: public,
            peers: vec![TunnelPeer {
                name: "phone".to_owned(),
                public_key: phone_public,
                endpoint: None,
                allowed_ips: vec!["10.75.0.7/32".parse()?],
                keepalive_secs: None,
            }],
        };
        backend.apply_tunnel(&tunnel, &private).await?;
        let listener = tokio::net::TcpListener::bind("10.75.0.1:8006").await?;
        let configuration = format!(
            "[Interface]\nPrivateKey = {}\nAddress = 10.75.0.7/32\n[Peer]\nPublicKey = {}\n\
             AllowedIPs = 10.75.0.0/24\nEndpoint = 127.0.0.1:51820\n",
            phone_private.as_str(),
            tunnel.public_key
        );
        let phone = whiter_client::Tunnel::open(&configuration).await?;
        let connecting = whiter_client::connect_tcp(Some(&phone), "10.75.0.1", 8006);
        let (near, far) = futures_util::future::join(connecting, listener.accept()).await;
        let (mut near, (mut far, from)) = (near?, far?);
        assert_eq!(from.ip().to_string(), "10.75.0.7");

        let data = vec![7; 50_000_000];
        let size = data.len();
        let begin = Instant::now();
        let sending = tokio::spawn(async move { near.write_all(&data).await });
        let mut received = vec![0; size];
        far.read_exact(&mut received).await?;
        sending.await??;
        println!(
            "{:.0} MB/s",
            size as f64 / 1e6 / begin.elapsed().as_secs_f64()
        );
        assert!(received.iter().all(|byte| *byte == 7));
        let status = backend.tunnel_status(&tunnel).await?;
        assert!(status[0].last_handshake.is_some());

        // Whoever is taken out of the tunnel does not get in any more.
        tunnel.peers.clear();
        backend.apply_tunnel(&tunnel, &private).await?;
        let refused = whiter_client::connect_tcp(Some(&phone), "10.75.0.1", 8006);
        let refused = tokio::time::timeout(Duration::from_secs(3), refused).await;
        assert!(!matches!(refused, Ok(Ok(_))));
        backend.remove_tunnel("mesh").await?;
        Ok(())
    })
}
