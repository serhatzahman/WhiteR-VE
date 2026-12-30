//! Looking after hosts: checks, the disks of pools, the recycle bin, and what a site needs
//! when it grows, such as a log server, a directory of people, and plans for a disaster.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};

use crate::connect::read_password;
use crate::output::{Format, confirm, say, size};
use crate::{Session, Switch};

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, name: &str) -> u64 {
    value.get(name).and_then(Value::as_u64).unwrap_or(0)
}

fn rows<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    let found = value.get(name).and_then(Value::as_array);
    found.map(Vec::as_slice).unwrap_or_default()
}

fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::from_iter(entries)
}

/// What a health check has found, worst first.
pub async fn checkup(session: &Session, node: Option<&str>) -> Result<()> {
    let request = ApiRequest::get(&["host", "checkup"]).on(node);
    let answer = session.client.call(&request).await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    say(&format!(
        "{}: {} of 100. {} of {} steps of the setup are done.",
        text(&answer, "node"),
        number(&answer, "score"),
        number(&answer, "setup_done"),
        number(&answer, "setup_total"),
    ))?;
    let rank = |finding: &Value| match text(finding, "status") {
        "fail" => 0,
        "warn" => 1,
        "hint" => 2,
        _ => 3,
    };
    let mut findings = rows(&answer, "findings").to_vec();
    findings.sort_by_key(rank);
    let columns = [
        ("STATE", "/status"),
        ("AREA", "/group"),
        ("CHECK", "/name"),
        ("ABOUT", "/subject"),
        ("VALUE", "/value"),
    ];
    session.format.list(&columns, &Value::from(findings))
}

/// Writes what somebody who helps needs to know about a host. It has no passwords in it.
pub async fn support_bundle(session: &Session, out: &Path, node: Option<&str>) -> Result<()> {
    let request = ApiRequest::new(Method::POST, &["host", "support-bundle"]).on(node);
    let bytes = crate::backup::download(session, &request, out).await?;
    let sentence = format!("Wrote {} ({}).", out.display(), size(bytes));
    let answer = object([("bytes", Value::from(bytes))]);
    session.format.done(&sentence, &answer)
}

#[derive(Subcommand)]
pub enum PoolsCommand {
    /// Show the disks of a pool and their errors.
    Show { pool: String },
    /// Add a disk to a pool as a mirror, so that the pool survives the loss of one disk.
    Mirror {
        pool: String,
        /// Id of an unused disk, as `whiterctl disks` shows it.
        disk: String,
        /// The disk of the pool that gets the mirror, if the pool has several.
        #[arg(long)]
        beside: Option<String>,
        /// The new disk is not empty, and everything on it may be deleted.
        #[arg(long)]
        erase: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Take a disk out of a mirror.
    Detach {
        pool: String,
        /// The disk as `pools show` names it.
        device: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Put an unused disk in the place of a disk of a pool, such as a failed one.
    Replace {
        pool: String,
        /// The disk as `pools show` names it.
        device: String,
        /// Id of an unused disk, as `whiterctl disks` shows it.
        disk: String,
        #[arg(long)]
        erase: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Read everything in a pool and compare the checksums. Takes hours on large pools.
    Check {
        pool: String,
        /// Stop a check that runs.
        #[arg(long)]
        stop: bool,
    },
    /// Check a pool every month, or not.
    Monthly { pool: String, mode: Switch },
}

fn scan_of(pool: &Value) -> String {
    let Some(scan) = pool.get("scan").filter(|scan| !scan.is_null()) else {
        return "never checked".to_owned();
    };
    let kind = match text(scan, "kind") {
        "resilver" => "rebuilding",
        _ => "check",
    };
    if scan.get("running").and_then(Value::as_bool) == Some(true) {
        let percent = scan.get("percent").and_then(Value::as_f64).unwrap_or(0.0);
        return format!("{kind} runs, {percent:.0} %");
    }
    let finished = scan.get("finished").and_then(Value::as_i64);
    let finished = finished.and_then(|at| chrono::DateTime::from_timestamp(at, 0));
    let day = finished.map(|at| at.format("%Y-%m-%d").to_string());
    format!(
        "{kind} of {}, {} errors",
        day.as_deref().unwrap_or("?"),
        number(scan, "errors")
    )
}

fn disks_of(pool: &Value) -> Vec<Value> {
    let of_group = |group: &Value| {
        let (name, layout) = (text(group, "name"), text(group, "layout"));
        let row = move |disk: &Value| {
            let errors = ["read_errors", "write_errors", "checksum_errors"];
            let errors: u64 = errors.iter().map(|name| number(disk, name)).sum();
            object([
                ("group", Value::from(format!("{name} ({layout})"))),
                ("device", Value::from(text(disk, "device"))),
                ("state", Value::from(text(disk, "state"))),
                ("errors", Value::from(errors)),
                ("model", Value::from(text(disk, "model"))),
                ("size", Value::from(size(number(disk, "size_bytes")))),
                ("note", Value::from(text(disk, "note"))),
            ])
        };
        rows(group, "disks").iter().map(row).collect::<Vec<_>>()
    };
    rows(pool, "groups").iter().flat_map(of_group).collect()
}

async fn pools_of(session: &Session, node: Option<&str>) -> Result<Value> {
    let request = ApiRequest::get(&["host", "pools"]).on(node);
    Ok(session.client.call(&request).await?)
}

async fn show_pools(session: &Session, node: Option<&str>) -> Result<()> {
    let answer = pools_of(session, node).await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    let row = |pool: &Value| {
        object([
            ("name", Value::from(text(pool, "name"))),
            ("state", Value::from(text(pool, "state"))),
            ("used", Value::from(size(number(pool, "used_bytes")))),
            ("size", Value::from(size(number(pool, "size_bytes")))),
            ("disks", Value::from(disks_of(pool).len())),
            (
                "monthly",
                pool.get("monthly_check").cloned().unwrap_or_default(),
            ),
            ("scan", Value::from(scan_of(pool))),
            ("problem", Value::from(text(pool, "problem"))),
        ])
    };
    let pools = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    let columns = [
        ("POOL", "/name"),
        ("STATE", "/state"),
        ("USED", "/used"),
        ("SIZE", "/size"),
        ("DISKS", "/disks"),
        ("MONTHLY CHECK", "/monthly"),
        ("LAST CHECK", "/scan"),
        ("PROBLEM", "/problem"),
    ];
    let rows: Vec<Value> = pools.iter().map(row).collect();
    session.format.list(&columns, &Value::from(rows))
}

/// The pools of a host as its disks see them, and what can be done about their disks.
pub async fn pools(
    session: &Session,
    node: Option<&str>,
    command: Option<PoolsCommand>,
) -> Result<()> {
    let Some(command) = command else {
        return show_pools(session, node).await;
    };
    let of = |pool: &str, method: Method, rest: &[&str]| {
        let path = ["host", "pools", pool].into_iter();
        let path: Vec<&str> = path.chain(rest.iter().copied()).collect();
        ApiRequest::new(method, &path).on(node)
    };
    match command {
        PoolsCommand::Show { pool } => {
            let answer = pools_of(session, node).await?;
            let all = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            let found = all.iter().find(|one| text(one, "name") == pool);
            let found = found.with_context(|| format!("there is no pool {pool}"))?;
            if session.format == Format::Json {
                return session.format.show(found);
            }
            say(&format!(
                "{pool}: {}, {}.",
                text(found, "state"),
                scan_of(found)
            ))?;
            let columns = [
                ("GROUP", "/group"),
                ("DISK", "/device"),
                ("STATE", "/state"),
                ("ERRORS", "/errors"),
                ("MODEL", "/model"),
                ("SIZE", "/size"),
                ("NOTE", "/note"),
            ];
            session.format.list(&columns, &Value::from(disks_of(found)))
        }
        PoolsCommand::Mirror {
            pool,
            disk,
            beside,
            erase,
            yes,
        } => {
            confirm(
                &format!("Add {disk} to {pool} as a mirror? The disk is used completely."),
                yes,
            )?;
            let body = object([
                ("disk", Value::from(disk)),
                ("beside", Value::from(beside)),
                ("erase", Value::from(erase)),
            ]);
            let request = of(&pool, Method::POST, &["disks"]).body(body);
            let answer = session.run(&request).await?;
            let sentence =
                format!("The disk is in {pool}. `whiterctl pools show {pool}` shows the copying.");
            session.format.done(&sentence, &answer)
        }
        PoolsCommand::Detach { pool, device, yes } => {
            confirm(
                &format!("Take {device} out of {pool}? The pool has one copy less then."),
                yes,
            )?;
            let request = of(&pool, Method::DELETE, &["disks"]).query("device", device.as_str());
            let answer = session.run(&request).await?;
            session
                .format
                .done(&format!("{device} is out of {pool}."), &answer)
        }
        PoolsCommand::Replace {
            pool,
            device,
            disk,
            erase,
            yes,
        } => {
            confirm(
                &format!("Put {disk} in the place of {device} in {pool}?"),
                yes,
            )?;
            let body = object([
                ("device", Value::from(device)),
                ("disk", Value::from(disk)),
                ("erase", Value::from(erase)),
            ]);
            let request = of(&pool, Method::POST, &["replace"]).body(body);
            let answer = session.run(&request).await?;
            let sentence = format!(
                "The new disk is in {pool}. `whiterctl pools show {pool}` shows the copying."
            );
            session.format.done(&sentence, &answer)
        }
        PoolsCommand::Check { pool, stop } => {
            let body = object([("stop", Value::from(stop))]);
            let request = of(&pool, Method::POST, &["scrub"]).body(body);
            let answer = session.run(&request).await?;
            let sentence = match stop {
                true => format!("The check of {pool} has stopped."),
                false => format!("{pool} is being checked."),
            };
            session.format.done(&sentence, &answer)
        }
        PoolsCommand::Monthly { pool, mode } => {
            let body = object([("monthly", Value::from(mode == Switch::On))]);
            let request = of(&pool, Method::PUT, &["check"]).body(body);
            let answer = session.run(&request).await?;
            let sentence = match mode {
                Switch::On => format!("{pool} is checked every month."),
                Switch::Off => format!("{pool} is not checked by itself any more."),
            };
            session.format.done(&sentence, &answer)
        }
    }
}

#[derive(Subcommand)]
pub enum BinCommand {
    /// Show the deleted workloads that can still come back.
    List,
    /// Bring a deleted workload back.
    Restore { vmid: u32 },
    /// Delete a workload of the recycle bin for good.
    Empty {
        vmid: u32,
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn bin(session: &Session, command: BinCommand) -> Result<()> {
    let deleted = ApiRequest::get(&["workloads", "deleted"]);
    match command {
        BinCommand::List => {
            let columns = [
                ("VMID", "/vmid"),
                ("NAME", "/name"),
                ("KIND", "/kind"),
                ("HOST", "/node"),
                ("DELETED (UTC)", "/deleted_utc"),
                ("BY", "/deleted_by"),
                ("GONE AFTER (UTC)", "/purge_utc"),
            ];
            let answer = session.client.call(&deleted).await?;
            session.format.list(&columns, &answer)
        }
        BinCommand::Restore { vmid } => {
            let path = ["workloads", &vmid.to_string(), "restore-deleted"];
            let answer = session.run(&ApiRequest::new(Method::POST, &path)).await?;
            session
                .format
                .done(&format!("Workload {vmid} is back. It is stopped."), &answer)
        }
        BinCommand::Empty { vmid, yes } => {
            let answer = session.client.call(&deleted).await?;
            let all = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            let found = all
                .iter()
                .find(|one| number(one, "vmid") == u64::from(vmid));
            let found = found.with_context(|| format!("{vmid} is not in the recycle bin"))?;
            let name = text(found, "name");
            confirm(
                &format!("Delete workload {vmid} ({name}) with all its data for good?"),
                yes,
            )?;
            let guarded = Guarded {
                request: ApiRequest::new(Method::DELETE, &["workloads", &vmid.to_string()]),
                project_id: text(found, "project_id").to_owned(),
                action: "workload.delete".to_owned(),
                target: format!("workload:{}", text(found, "workload")),
            };
            let answer = session.run_guarded(&guarded).await?;
            session
                .format
                .done(&format!("Workload {vmid} ({name}) is gone."), &answer)
        }
    }
}

/// How well each workload is protected by its backups.
pub async fn protection(session: &Session) -> Result<()> {
    let answer = session
        .client
        .call(&ApiRequest::get(&["backup", "protection"]))
        .await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    say(&format!(
        "{} of 100: {} well protected, {} fairly, {} weakly, {} not at all.",
        number(&answer, "score"),
        number(&answer, "good"),
        number(&answer, "fair"),
        number(&answer, "weak"),
        number(&answer, "none"),
    ))?;
    let columns = [
        ("VMID", "/vmid"),
        ("NAME", "/name"),
        ("LEVEL", "/level"),
        ("COPIES", "/copies"),
        ("LAST (UTC)", "/last_utc"),
        ("TESTED", "/tested"),
        ("MISSING", "/gaps"),
    ];
    let workloads = answer.get("workloads").cloned().unwrap_or_default();
    session.format.list(&columns, &workloads)
}

#[derive(Args)]
pub struct PolicyArgs {
    vmid: u32,
    /// Start the workload when its host starts.
    #[arg(long)]
    autostart: Option<Switch>,
    /// Lower numbers start first.
    #[arg(long)]
    start_order: Option<u16>,
    /// Seconds to wait after this workload before the next one starts.
    #[arg(long)]
    start_delay: Option<u32>,
}

async fn workload(session: &Session, vmid: u32) -> Result<Value> {
    let request = ApiRequest::get(&["workloads", &vmid.to_string()]);
    Ok(session.client.call(&request).await?)
}

/// Shows or changes when a workload starts after its host.
pub async fn policy(session: &Session, args: &PolicyArgs) -> Result<()> {
    let path = ["workloads", &args.vmid.to_string(), "policy"];
    let mut policy = session.client.call(&ApiRequest::get(&path)).await?;
    let changes = [
        (
            "autostart",
            args.autostart.map(|mode| Value::from(mode == Switch::On)),
        ),
        ("start_order", args.start_order.map(Value::from)),
        ("start_delay_secs", args.start_delay.map(Value::from)),
    ];
    if changes.iter().all(|(_, change)| change.is_none()) {
        return session.format.show(&policy);
    }
    let fields = policy
        .as_object_mut()
        .context("the workload has no policy")?;
    // The cluster refuses fields that it does not know from this request.
    let known_fields = [
        "high_availability",
        "autostart",
        "priority",
        "pinned",
        "start_order",
        "start_delay_secs",
    ];
    fields.retain(|name, _| known_fields.contains(&name.as_str()));
    for (name, change) in changes {
        if let Some(change) = change {
            fields.insert(name.to_owned(), change);
        }
    }
    let request = ApiRequest::new(Method::PUT, &path).body(policy);
    let answer = session.run(&request).await?;
    let sentence = format!("The policy of workload {} is changed.", args.vmid);
    session.format.done(&sentence, &answer)
}

#[derive(Args)]
pub struct CpuArgs {
    vmid: u32,
    /// Most of a core that it may use, in percent: 150 is one and a half cores.
    #[arg(long)]
    limit: Option<u32>,
    /// Its share when hosts are busy, from 1 to 10000. Others have 100.
    #[arg(long)]
    weight: Option<u32>,
    /// The cores of the host that it may run on, such as 0,1.
    #[arg(long, value_delimiter = ',')]
    cores: Vec<u16>,
    /// Take all limits away.
    #[arg(long, conflicts_with_all = ["limit", "weight", "cores"])]
    clear: bool,
}

/// Shows or changes how much of the processors a workload may use.
pub async fn cpu(session: &Session, args: &CpuArgs) -> Result<()> {
    let known = workload(session, args.vmid).await?;
    let now = known.get("cpu_control").cloned().unwrap_or_default();
    let is_asked = args.limit.is_some() || args.weight.is_some() || !args.cores.is_empty();
    if !is_asked && !args.clear {
        return session.format.show(&now);
    }
    let kept = |name: &str| now.get(name).cloned().unwrap_or_default();
    let body = match args.clear {
        true => object([("cores", Value::from(Vec::<u16>::new()))]),
        false => object([
            (
                "limit_percent",
                args.limit
                    .map_or_else(|| kept("limit_percent"), Value::from),
            ),
            (
                "weight",
                args.weight.map_or_else(|| kept("weight"), Value::from),
            ),
            (
                "cores",
                match args.cores.is_empty() {
                    true => now
                        .get("cores")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                    false => Value::from(args.cores.clone()),
                },
            ),
        ]),
    };
    let path = ["workloads", &args.vmid.to_string(), "cpu"];
    let request = ApiRequest::new(Method::PUT, &path).body(body);
    let answer = session.run(&request).await?;
    let sentence = format!("The limits of workload {} are changed.", args.vmid);
    session.format.done(&sentence, &answer)
}

/// What of the host a VM gets for itself: --pci or --usb.
#[derive(Args)]
pub struct AttachArgs {
    vmid: u32,
    /// Address of a card of the host, as `whiterctl devices` shows it, such as 0000:01:00.0.
    #[arg(long, conflicts_with = "usb", required_unless_present = "usb")]
    pci: Option<String>,
    /// A part of a graphics card that can be shared, as `whiterctl devices` names it.
    #[arg(long, requires = "pci")]
    vgpu: Option<String>,
    /// A USB device as VENDOR:PRODUCT in hexadecimal digits, such as 046d:c52b.
    #[arg(long)]
    usb: Option<String>,
}

/// The two numbers of a USB device, which `lsusb` writes as `046d:c52b`.
fn usb_numbers(named: &str) -> Result<(u16, u16)> {
    let (vendor, product) = named
        .split_once(':')
        .context("a USB device is named as VENDOR:PRODUCT")?;
    let number = |digits: &str| {
        let digits = digits.trim();
        let digits = digits.strip_prefix("0x").unwrap_or(digits);
        u16::from_str_radix(digits, 16)
            .with_context(|| format!("{digits} is not up to four hexadecimal digits"))
    };
    Ok((number(vendor)?, number(product)?))
}

pub async fn attach(session: &Session, args: AttachArgs) -> Result<()> {
    let body = match (args.pci, args.usb) {
        (Some(address), _) => object([
            ("type", Value::from("pci")),
            ("address", Value::from(address)),
            ("vgpu", Value::from(args.vgpu)),
        ]),
        (None, Some(usb)) => {
            let (vendor, product) = usb_numbers(&usb)?;
            object([
                ("type", Value::from("usb")),
                ("vendor_id", Value::from(vendor)),
                ("product_id", Value::from(product)),
            ])
        }
        (None, None) => bail!("name a device with --pci or --usb"),
    };
    let path = ["workloads", &args.vmid.to_string(), "devices"];
    let request = ApiRequest::new(Method::POST, &path).body(body);
    let answer = session.run(&request).await?;
    let sentence = format!("Workload {} has the device.", args.vmid);
    session.format.done(&sentence, &answer)
}

/// The cards of a host that a VM can get for itself, and how graphics cards can be shared.
pub async fn devices(session: &Session, node: Option<&str>) -> Result<()> {
    let request = ApiRequest::get(&["host", "pci-devices"]).on(node);
    let answer = session.client.call(&request).await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    let row = |card: &Value| {
        let kind =
            |kind: &Value| format!("{} ({} free)", text(kind, "id"), number(kind, "available"));
        let kinds: Vec<String> = rows(card, "vgpu_kinds").iter().map(kind).collect();
        object([
            ("address", Value::from(text(card, "address"))),
            ("class", Value::from(text(card, "class"))),
            (
                "id",
                Value::from(format!(
                    "{}:{}",
                    text(card, "vendor_id"),
                    text(card, "device_id")
                )),
            ),
            ("driver", Value::from(text(card, "driver"))),
            (
                "group",
                card.get("iommu_group").cloned().unwrap_or_default(),
            ),
            ("shared", Value::from(kinds)),
        ])
    };
    let cards = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    let columns = [
        ("ADDRESS", "/address"),
        ("CLASS", "/class"),
        ("ID", "/id"),
        ("DRIVER", "/driver"),
        ("GROUP", "/group"),
        ("CAN BE SHARED AS", "/shared"),
    ];
    let rows: Vec<Value> = cards.iter().map(row).collect();
    session.format.list(&columns, &Value::from(rows))
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum BondMode {
    /// One card works, the others wait. Needs nothing from the switch.
    ActiveBackup,
    /// All cards work together. The switch has to be set up for LACP on these ports.
    Lacp,
    /// All cards work together without help of the switch.
    Balance,
}

#[derive(Subcommand)]
pub enum UplinkCommand {
    /// Connect the host through these network cards. Several of them become a bond.
    Set {
        #[arg(required = true)]
        cards: Vec<String>,
        #[arg(long, value_enum, default_value = "active_backup")]
        mode: BondMode,
        #[arg(long, short)]
        yes: bool,
    },
}

/// The network cards that connect a host to the outside.
pub async fn uplink(
    session: &Session,
    node: Option<&str>,
    command: Option<UplinkCommand>,
) -> Result<()> {
    let path = ["host", "uplink"];
    let Some(UplinkCommand::Set { cards, mode, yes }) = command else {
        let answer = session
            .client
            .call(&ApiRequest::get(&path).on(node))
            .await?;
        if session.format == Format::Json {
            return session.format.show(&answer);
        }
        if let Some(mode) = answer.get("mode").and_then(Value::as_str) {
            say(&format!("The cards work as a bond: {mode}."))?;
        }
        let columns = [
            ("CARD", "/name"),
            ("MAC", "/mac"),
            ("MBIT/S", "/speed_mbps"),
            ("CABLE", "/connected"),
            ("USED", "/uplink"),
        ];
        let cards = answer.get("cards").cloned().unwrap_or_default();
        return session.format.list(&columns, &cards);
    };
    confirm(
        "Change how the host is connected? Its network is gone for a moment. If it has no \
         connection afterwards, it takes the change back by itself.",
        yes,
    )?;
    let mode = match mode {
        BondMode::ActiveBackup => "active_backup",
        BondMode::Lacp => "lacp",
        BondMode::Balance => "balance",
    };
    let body = object([("cards", Value::from(cards)), ("mode", Value::from(mode))]);
    let request = ApiRequest::new(Method::PUT, &path).on(node).body(body);
    let answer = session.run(&request).await?;
    session
        .format
        .done("The host is connected through these cards.", &answer)
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Transport {
    Udp,
    Tcp,
}

#[derive(Subcommand)]
pub enum SyslogCommand {
    /// Show where the logs go.
    Show,
    /// Send who did what, and what people are told about, to a log server.
    Set {
        /// Name or address of the log server.
        server: String,
        #[arg(long, default_value_t = 514)]
        port: u16,
        #[arg(long, value_enum, default_value = "udp")]
        protocol: Transport,
        /// Do not send who did what.
        #[arg(long)]
        no_audit: bool,
        /// Do not send what people are told about.
        #[arg(long)]
        no_notices: bool,
    },
    /// Send a line to see whether it arrives.
    Test,
    /// Stop sending.
    Remove,
}

pub async fn syslog(session: &Session, command: SyslogCommand) -> Result<()> {
    let path = ["syslog"];
    match command {
        SyslogCommand::Show => {
            let answer = session.client.call(&ApiRequest::get(&path)).await?;
            session.format.show(&answer)
        }
        SyslogCommand::Set {
            server,
            port,
            protocol,
            no_audit,
            no_notices,
        } => {
            let protocol = match protocol {
                Transport::Udp => "udp",
                Transport::Tcp => "tcp",
            };
            let body = object([
                ("server", Value::from(server.as_str())),
                ("port", Value::from(port)),
                ("protocol", Value::from(protocol)),
                ("audit", Value::from(!no_audit)),
                ("notices", Value::from(!no_notices)),
            ]);
            let request = ApiRequest::new(Method::PUT, &path).body(body);
            let answer = session.run(&request).await?;
            let sentence = format!("Logs go to {server}. `whiterctl syslog test` sends a line.");
            session.format.done(&sentence, &answer)
        }
        SyslogCommand::Test => {
            let request = ApiRequest::new(Method::POST, &["syslog", "test"]);
            let answer = session.run(&request).await?;
            session
                .format
                .done("A line is sent. Look for it on the log server.", &answer)
        }
        SyslogCommand::Remove => {
            let answer = session.run(&ApiRequest::new(Method::DELETE, &path)).await?;
            session.format.done("Logs stay on the hosts.", &answer)
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum Role {
    ReadOnly,
    Operator,
    Admin,
}

#[derive(Args)]
pub struct DirectoryArgs {
    /// Such as ldaps://dc.example.org.
    url: String,
    /// Where the people are, such as dc=example,dc=org.
    #[arg(long)]
    base_dn: String,
    /// The account that looks for people. Its password is asked for.
    #[arg(long)]
    bind_dn: Option<String>,
    /// What holds the name that people type: sAMAccountName in Active Directory.
    #[arg(long, default_value = "uid")]
    user_attribute: String,
    /// Full name of the group whose members are administrators here, such as
    /// CN=VE Admins,OU=Groups,DC=example,DC=org. `directory test` shows the groups of somebody.
    #[arg(long)]
    admin_group: Option<String>,
    /// What everybody else may do. Without it, only the group above can log in.
    #[arg(long, value_enum)]
    role: Option<Role>,
    /// The projects of everybody else. Can be given several times.
    #[arg(long = "project", requires = "role")]
    projects: Vec<String>,
    /// PEM file with the certificate that has signed the one of the server.
    #[arg(long)]
    ca_file: Option<PathBuf>,
    /// Read the password from the standard input.
    #[arg(long)]
    password_stdin: bool,
    /// Keep the password that the cluster already has.
    #[arg(long, conflicts_with = "password_stdin")]
    keep_password: bool,
}

#[derive(Subcommand)]
pub enum DirectoryCommand {
    /// Show how people of a directory log in.
    Show,
    /// Let the people of an LDAP directory or of Active Directory log in.
    Set(Box<DirectoryArgs>),
    /// Look somebody up to see what they would get here.
    Test { username: String },
    /// Only people that the cluster knows itself can log in again.
    Remove {
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn directory(session: &Session, command: DirectoryCommand) -> Result<()> {
    let path = ["auth", "directory"];
    match command {
        DirectoryCommand::Show => {
            let answer = session.client.call(&ApiRequest::get(&path)).await?;
            session.format.show(&answer)
        }
        DirectoryCommand::Set(args) => {
            let certificate = match &args.ca_file {
                Some(file) => Some(
                    std::fs::read_to_string(file)
                        .with_context(|| format!("failed to read {}", file.display()))?,
                ),
                None => None,
            };
            let role = args.role.map(|role| match role {
                Role::ReadOnly => "read_only",
                Role::Operator => "operator",
                Role::Admin => "admin",
            });
            let new_users = role.map(|role| {
                object([
                    ("role", Value::from(role)),
                    ("allowed_projects", Value::from(args.projects.clone())),
                ])
            });
            let mut body = object([
                ("url", Value::from(args.url.as_str())),
                ("base_dn", Value::from(args.base_dn.as_str())),
                ("bind_dn", Value::from(args.bind_dn.clone())),
                ("user_attribute", Value::from(args.user_attribute.as_str())),
                ("admin_group", Value::from(args.admin_group.clone())),
                ("new_users", new_users.unwrap_or_default()),
                ("ca_certificate", Value::from(certificate)),
            ]);
            if let Some(account) = args.bind_dn.as_ref().filter(|_| !args.keep_password) {
                let prompt = format!("Password of {account}: ");
                let password = read_password(&prompt, args.password_stdin)?;
                if let Some(fields) = body.as_object_mut() {
                    fields.insert("bind_password".to_owned(), Value::from(password.as_str()));
                }
            }
            let request = ApiRequest::new(Method::PUT, &path).body(body);
            let answer = session.run(&request).await?;
            let sentence = "People of the directory can log in. `whiterctl directory test NAME` \
                            shows what somebody gets.";
            session.format.done(sentence, &answer)
        }
        DirectoryCommand::Test { username } => {
            let body = object([("username", Value::from(username.as_str()))]);
            let request = ApiRequest::new(Method::POST, &["auth", "directory", "test"]).body(body);
            let answer = session.run(&request).await?;
            if session.format == Format::Json {
                return session.format.show(&answer);
            }
            match answer.get("found").and_then(Value::as_bool) {
                Some(true) => {
                    let role = answer.get("role").and_then(Value::as_str);
                    let groups: Vec<&str> = rows(&answer, "groups")
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    say(&format!(
                        "{username} is in the directory and {}. Groups: {}.",
                        role.map_or_else(
                            || "may not log in".to_owned(),
                            |role| format!("logs in as {role}")
                        ),
                        match groups.is_empty() {
                            true => "none".to_owned(),
                            false => groups.join(", "),
                        }
                    ))
                }
                _ => say(&format!("{username} is not in the directory.")),
            }
        }
        DirectoryCommand::Remove { yes } => {
            confirm("Stop letting the people of the directory log in?", yes)?;
            let answer = session.run(&ApiRequest::new(Method::DELETE, &path)).await?;
            session
                .format
                .done("The directory is not asked any more.", &answer)
        }
    }
}

#[derive(Subcommand)]
pub enum UpdateAllCommand {
    /// Show which host runs which version, and how far an update of all hosts is.
    Status,
    /// Update one host after the other.
    Start {
        /// The newest version if this is left out.
        #[arg(long)]
        version: Option<String>,
        /// Leave the workloads where they are. They go on while a host is updated.
        #[arg(long)]
        no_empty: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Do not go on to the next host.
    Stop,
}

pub async fn update_all(session: &Session, command: UpdateAllCommand) -> Result<()> {
    let path = ["cluster", "update"];
    let known = session.client.call(&ApiRequest::get(&path)).await?;
    match command {
        UpdateAllCommand::Status => {
            if session.format == Format::Json {
                return session.format.show(&known);
            }
            let plan = known.get("plan").filter(|plan| !plan.is_null());
            let step_of = |node: &str| {
                let steps = plan.map(|plan| rows(plan, "steps")).unwrap_or_default();
                steps.iter().find(|step| text(step, "node") == node)
            };
            let row = |host: &Value| {
                let step = step_of(text(host, "node"));
                object([
                    ("node", Value::from(text(host, "node"))),
                    ("online", host.get("online").cloned().unwrap_or_default()),
                    ("version", host.get("version").cloned().unwrap_or_default()),
                    ("state", Value::from(step.map(|step| text(step, "state")))),
                    (
                        "problem",
                        Value::from(step.map(|step| text(step, "problem"))),
                    ),
                ])
            };
            if let Some(plan) = plan {
                let end = match plan.get("finished_utc").and_then(Value::as_str) {
                    Some(finished) => format!("ended at {finished}"),
                    None => "runs".to_owned(),
                };
                say(&format!("The update to {} {end}.", text(plan, "version")))?;
            } else if let Some(latest) = known.get("latest").and_then(Value::as_str) {
                say(&format!("The newest version is {latest}."))?;
            }
            let columns = [
                ("HOST", "/node"),
                ("ONLINE", "/online"),
                ("VERSION", "/version"),
                ("UPDATE", "/state"),
                ("PROBLEM", "/problem"),
            ];
            let rows: Vec<Value> = rows(&known, "nodes").iter().map(row).collect();
            session.format.list(&columns, &Value::from(rows))
        }
        UpdateAllCommand::Start {
            version,
            no_empty,
            yes,
        } => {
            let latest = known.get("latest").and_then(Value::as_str);
            let version = version.or_else(|| latest.map(str::to_owned));
            let version = version.context("no new version is known. Name one with --version.")?;
            confirm(
                &format!("Install {version} on all hosts, one after the other?"),
                yes,
            )?;
            let body = object([
                ("version", Value::from(version.as_str())),
                ("empty_first", Value::from(!no_empty)),
            ]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.client.call(&request).await?;
            let sentence = format!(
                "{version} is being installed. `whiterctl update-all status` shows how far it is."
            );
            session.format.done(&sentence, &answer)
        }
        UpdateAllCommand::Stop => {
            let request = ApiRequest::new(Method::DELETE, &path);
            let answer = session.client.call(&request).await?;
            session
                .format
                .done("The update does not go on to the next host.", &answer)
        }
    }
}

#[derive(Subcommand)]
pub enum RecoveryCommand {
    /// Show the plans for the day a site is lost.
    List,
    /// Show the copies of other sites that are here.
    Copies,
    /// Make a plan: which copies become workloads, in which order.
    Add {
        name: String,
        /// Name of a copy, with the seconds to wait after it: web=60. In the order of the start.
        #[arg(long = "copy", required = true, value_name = "NAME[=SECONDS]")]
        copies: Vec<String>,
        #[arg(long, default_value = "*")]
        project: String,
        /// The bridge that tests use. Without it, tests have no network at all.
        #[arg(long)]
        test_bridge: Option<String>,
        /// Only make the workloads, do not start them.
        #[arg(long)]
        no_start: bool,
    },
    /// Try a plan out with workloads that reach nobody.
    Try { plan: String },
    /// Carry a plan out, because the other site is lost.
    Run {
        plan: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove what the last test has made.
    CleanUp { plan: String },
    Delete {
        plan: String,
        #[arg(long, short)]
        yes: bool,
    },
}

/// The id of a plan, which can be named by its name.
async fn plan_id(session: &Session, plan: &str) -> Result<String> {
    let request = ApiRequest::get(&["replication", "plans"]);
    let plans = session.client.call(&request).await?;
    let all = plans.as_array().map(Vec::as_slice).unwrap_or_default();
    let is_it = |one: &&Value| text(one, "name") == plan || text(one, "id") == plan;
    let found = all.iter().find(is_it);
    let found = found.with_context(|| format!("there is no plan {plan}"))?;
    Ok(text(found, "id").to_owned())
}

pub async fn recovery(session: &Session, command: RecoveryCommand) -> Result<()> {
    let plans = ["replication", "plans"];
    let replicas = ApiRequest::get(&["replication", "replicas"]);
    match command {
        RecoveryCommand::List => {
            let answer = session.client.call(&ApiRequest::get(&plans)).await?;
            if session.format == Format::Json {
                return session.format.show(&answer);
            }
            let row = |plan: &Value| {
                let last = plan.get("last_run").filter(|last| !last.is_null());
                let state = last.map(|last| {
                    let kind = match last.get("test").and_then(Value::as_bool) {
                        Some(true) => "test",
                        _ => "run",
                    };
                    match (text(last, "problem"), text(last, "finished_utc")) {
                        ("", "") => format!("{kind} runs"),
                        ("", finished) => format!("{kind} of {finished}"),
                        (problem, _) => format!("{kind} failed: {problem}"),
                    }
                });
                object([
                    ("name", Value::from(text(plan, "name"))),
                    ("project", Value::from(text(plan, "project_id"))),
                    ("steps", Value::from(rows(plan, "steps").len())),
                    ("last", Value::from(state)),
                    ("id", Value::from(text(plan, "id"))),
                ])
            };
            let all = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            let columns = [
                ("NAME", "/name"),
                ("PROJECT", "/project"),
                ("COPIES", "/steps"),
                ("LAST", "/last"),
                ("ID", "/id"),
            ];
            let rows: Vec<Value> = all.iter().map(row).collect();
            session.format.list(&columns, &Value::from(rows))
        }
        RecoveryCommand::Copies => {
            let columns = [
                ("NAME", "/name"),
                ("VMID", "/vmid"),
                ("KIND", "/kind"),
                ("FROM", "/source"),
                ("PROJECT", "/project_id"),
                ("POINTS", "/points"),
            ];
            let answer = session.client.call(&replicas).await?;
            session.format.list(&columns, &answer)
        }
        RecoveryCommand::Add {
            name,
            copies,
            project,
            test_bridge,
            no_start,
        } => {
            let known = session.client.call(&replicas).await?;
            let known = known.as_array().map(Vec::as_slice).unwrap_or_default();
            let mut steps = Vec::new();
            for (order, copy) in copies.iter().enumerate() {
                let (copy, delay) = match copy.split_once('=') {
                    Some((copy, delay)) => {
                        let delay: u32 = delay
                            .parse()
                            .with_context(|| format!("{delay} is not a number of seconds"))?;
                        (copy, delay)
                    }
                    None => (copy.as_str(), 0),
                };
                let mut found = known.iter().filter(|one| text(one, "name") == copy);
                let first = found
                    .next()
                    .with_context(|| format!("there is no copy called {copy}"))?;
                if found.next().is_some() {
                    bail!("several copies are called {copy}");
                }
                steps.push(object([
                    ("source", Value::from(text(first, "source"))),
                    ("workload", Value::from(text(first, "workload_id"))),
                    ("vmid", Value::from(number(first, "vmid"))),
                    ("order", Value::from(order)),
                    ("delay_secs", Value::from(delay)),
                    ("start", Value::from(!no_start)),
                ]));
            }
            let body = object([
                ("name", Value::from(name.as_str())),
                ("project_id", Value::from(project)),
                ("test_bridge", Value::from(test_bridge)),
                ("steps", Value::from(steps)),
            ]);
            let request = ApiRequest::new(Method::POST, &plans).body(body);
            let answer = session.run(&request).await?;
            let sentence = format!("The plan is kept. `whiterctl recovery try {name}` tries it.");
            session.format.done(&sentence, &answer)
        }
        RecoveryCommand::Try { plan } => {
            let id = plan_id(session, &plan).await?;
            let body = object([("test", Value::from(true))]);
            let path = ["replication", "plans", id.as_str(), "run"];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            let sentence = format!(
                "The plan works. `whiterctl recovery clean-up {plan}` removes what the test made."
            );
            session.format.done(&sentence, &answer)
        }
        RecoveryCommand::Run { plan, yes } => {
            let id = plan_id(session, &plan).await?;
            confirm(
                &format!(
                    "Carry {plan} out? Its copies become workloads that take the place of the \
                     originals."
                ),
                yes,
            )?;
            let body = object([("test", Value::from(false))]);
            let path = ["replication", "plans", id.as_str(), "run"];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            session.format.done("The plan is carried out.", &answer)
        }
        RecoveryCommand::CleanUp { plan } => {
            let id = plan_id(session, &plan).await?;
            let path = ["replication", "plans", id.as_str(), "clean-up"];
            let answer = session.run(&ApiRequest::new(Method::POST, &path)).await?;
            session
                .format
                .done("What the test has made is removed.", &answer)
        }
        RecoveryCommand::Delete { plan, yes } => {
            let id = plan_id(session, &plan).await?;
            confirm(&format!("Delete the plan {plan}?"), yes)?;
            let path = ["replication", "plans", id.as_str()];
            let answer = session.run(&ApiRequest::new(Method::DELETE, &path)).await?;
            session.format.done("The plan is deleted.", &answer)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_devices_are_named_as_lsusb_writes_them() {
        assert_eq!(usb_numbers("0781:5597").ok(), Some((0x0781, 0x5597)));
        assert_eq!(usb_numbers("0x046D:0xC52B").ok(), Some((0x046d, 0xc52b)));
        assert_eq!(usb_numbers("1d6b:2").ok(), Some((0x1d6b, 2)));
        assert!(usb_numbers("0781").is_err());
        assert!(usb_numbers("0781:").is_err());
        assert!(usb_numbers("0781:55977").is_err());
        assert!(usb_numbers("sandisk:stick").is_err());
    }
}
