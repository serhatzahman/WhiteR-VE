//! Asks Network UPS Tools about the battery of the host.
//!
//! For a device at a USB port of its own, the host runs a driver and a server that only it can
//! reach. They have a configuration of their own, apart from what else the tools may do here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rand::Rng;
use rand::distributions::Alphanumeric;
use rand::rngs::OsRng;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult, UpsSource, UpsStatus};
use zeroize::Zeroizing;

use crate::command::run_command;

const USUAL_PORT: u16 = 3493;
/// Not the usual one, because a server of the operating system may use that.
const OWN_PORT: u16 = 3494;
const DEVICE: &str = "whiter";
const PROGRAM_DIRS: [&str; 5] = [
    "/usr/lib/nut",
    "/lib/nut",
    "/usr/libexec/nut",
    "/usr/lib/ups/driver",
    "/usr/sbin",
];
const ANSWER: Duration = Duration::from_secs(5);
/// Some devices take a while to describe themselves.
const START: Duration = Duration::from_secs(60);
const MAX_LINES: usize = 1000;
/// Time for the operating system to end after it was asked to.
const OUTLETS_OFF_SECS: u32 = 120;
const OUTLETS_ON_SECS: u32 = 150;

fn failed(what: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(format!("the UPS cannot be asked: {what}"))
}

/// A conversation with a server of Network UPS Tools.
struct Client {
    stream: BufReader<TcpStream>,
}

impl Client {
    async fn connect(address: &str) -> CoreResult<Self> {
        let connecting = TcpStream::connect(address);
        let stream = tokio::time::timeout(ANSWER, connecting).await;
        let stream = stream
            .map_err(|_| failed(format!("{address} does not answer")))?
            .map_err(|err| failed(format!("{address}: {err}")))?;
        Ok(Self {
            stream: BufReader::new(stream),
        })
    }

    async fn line(&mut self) -> CoreResult<String> {
        let mut line = String::new();
        let reading = self.stream.read_line(&mut line);
        let count = tokio::time::timeout(ANSWER, reading).await;
        match count {
            Ok(Ok(count)) if count > 0 => Ok(line.trim_end().to_owned()),
            Ok(Err(err)) => Err(failed(err)),
            Ok(Ok(_)) => Err(failed("the server has ended the conversation")),
            Err(_) => Err(failed("the server does not answer")),
        }
    }

    async fn ask(&mut self, question: &str) -> CoreResult<String> {
        let question = Zeroizing::new(format!("{question}\n"));
        let writing = self.stream.get_mut().write_all(question.as_bytes());
        writing.await.map_err(failed)?;
        let answer = self.line().await?;
        match answer.strip_prefix("ERR ") {
            Some("DATA-STALE" | "DRIVER-NOT-CONNECTED") => {
                Err(failed("the device does not answer"))
            }
            Some("UNKNOWN-UPS") => Err(failed("the server does not know a device of this name")),
            Some(problem) => Err(failed(problem)),
            None => Ok(answer),
        }
    }

    /// Everything the server knows about the device.
    async fn variables(&mut self, name: &str) -> CoreResult<BTreeMap<String, String>> {
        self.ask(&format!("LIST VAR {name}")).await?;
        let prefix = format!("VAR {name} ");
        let mut variables = BTreeMap::new();
        for _ in 0..MAX_LINES {
            let line = self.line().await?;
            if line.starts_with("END LIST") {
                return Ok(variables);
            }
            let entry = line.strip_prefix(&prefix);
            if let Some((key, value)) = entry.and_then(|entry| entry.split_once(' ')) {
                let value = value.trim_matches('"').replace("\\\"", "\"");
                variables.insert(key.to_owned(), value);
            }
        }
        Err(failed("the server never stops talking"))
    }
}

fn describe(variables: &BTreeMap<String, String>) -> CoreResult<UpsStatus> {
    let status = variables.get("ups.status");
    let status = status.ok_or_else(|| failed("the device does not say how it is"))?;
    let has = |flag: &str| status.split_whitespace().any(|word| word == flag);
    let number = |name: &str| -> Option<f64> {
        let value: f64 = variables.get(name)?.parse().ok()?;
        (value.is_finite() && value >= 0.0).then_some(value)
    };
    // Numbers that do not fit end at the largest one that does.
    let percent = |name: &str| number(name).map(|value| value.min(255.0) as u8);
    let words = ["device.mfr", "device.model"].map(|name| variables.get(name));
    let words: Vec<&str> = words
        .into_iter()
        .flatten()
        .map(|word| word.trim())
        .collect();
    let model = words.join(" ");
    Ok(UpsStatus {
        on_battery: has("OB"),
        is_low: has("LB"),
        asks_to_end: has("FSD"),
        charge_pct: percent("battery.charge").map(|charge| charge.min(100)),
        runtime_secs: number("battery.runtime").map(|secs| secs.min(f64::from(u32::MAX)) as u32),
        load_pct: percent("ups.load"),
        model: (!model.is_empty()).then_some(model),
        needs_battery: has("RB"),
    })
}

/// The driver and the server for a device at this host.
pub struct LocalUps {
    dir: PathBuf,
    driver: String,
    /// `auto`, or a file for a device that only exists in tests.
    port: String,
}

impl LocalUps {
    pub fn new(dir: PathBuf, driver: &str, port: &str) -> Self {
        Self {
            dir,
            driver: driver.to_owned(),
            port: port.to_owned(),
        }
    }

    fn config(&self) -> String {
        let (driver, port) = (&self.driver, &self.port);
        let mut config = format!("[{DEVICE}]\ndriver = {driver}\nport = {port}\n");
        if port == "auto" {
            config += &format!("offdelay = {OUTLETS_OFF_SECS}\nondelay = {OUTLETS_ON_SECS}\n");
        }
        config
    }

    fn pid_files(&self) -> [PathBuf; 2] {
        // The driver was perhaps another one before.
        let is_driver = |name: &str| name.ends_with(&format!("-{DEVICE}.pid"));
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut names = entries.map(|entry| entry.file_name().to_string_lossy().into_owned());
        let driver = names.find(|name| is_driver(name)).unwrap_or_default();
        [self.dir.join("upsd.pid"), self.dir.join(driver)]
    }

    /// Ends both programs.
    pub async fn stop(&self) {
        for file in self.pid_files() {
            let pid = std::fs::read_to_string(&file).unwrap_or_default();
            let Ok(pid) = pid.trim().parse::<u32>() else {
                continue;
            };
            let program = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
            if PROGRAM_DIRS.iter().any(|dir| program.starts_with(dir)) {
                let pid = pid.to_string();
                let mut command = Command::new("kill");
                if let Err(err) = run_command(command.args(["-TERM", &pid]), ANSWER).await {
                    tracing::warn!(error = %err, "failed to end a program of the UPS");
                }
            }
            let _ = std::fs::remove_file(&file);
        }
    }

    async fn run(&self, program: &str, args: &[&str]) -> CoreResult<()> {
        let paths = PROGRAM_DIRS.iter().map(|dir| Path::new(dir).join(program));
        let path = paths.into_iter().find(|path| path.is_file());
        let path = path.ok_or_else(|| {
            CoreError::Unsupported(format!(
                "{program} is missing on this host. It is part of Network UPS Tools, which \
                 `apt install nut-server` adds"
            ))
        })?;
        let mut command = Command::new(path);
        command
            .args(args)
            .env("NUT_CONFPATH", &self.dir)
            .env("NUT_STATEPATH", &self.dir)
            .env("NUT_ALTPIDPATH", &self.dir);
        let result = run_command(&mut command, START).await;
        // What the driver says about the device helps whoever connects it.
        result.map(|_| ()).map_err(|err| match err {
            CoreError::Hypervisor(reason) => failed(reason),
            other => other,
        })
    }

    fn write(&self) -> CoreResult<()> {
        use std::io::Write as _;
        let problem = |err: std::io::Error| {
            CoreError::Storage(format!("failed to prepare {}: {err}", self.dir.display()))
        };
        std::fs::create_dir_all(&self.dir).map_err(problem)?;
        let password: String = OsRng
            .sample_iter(Alphanumeric)
            .take(32)
            .map(char::from)
            .collect();
        let password = Zeroizing::new(password);
        let users = format!(
            "[{DEVICE}]\npassword = {}\nactions = SET\ninstcmds = ALL\n",
            *password
        );
        for (name, content) in [
            ("ups.conf", self.config()),
            ("upsd.conf", format!("LISTEN 127.0.0.1 {OWN_PORT}\n")),
            ("upsd.users", users),
            ("password", password.to_string()),
        ] {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(self.dir.join(name)).map_err(problem)?;
            file.write_all(content.as_bytes()).map_err(problem)?;
        }
        Ok(())
    }

    async fn start(&self) -> CoreResult<()> {
        self.stop().await;
        self.write()?;
        self.run(&self.driver, &["-a", DEVICE, "-u", "root"])
            .await?;
        self.run("upsd", &["-u", "root"]).await
    }

    async fn variables(&self) -> CoreResult<BTreeMap<String, String>> {
        let mut client = Client::connect(&format!("127.0.0.1:{OWN_PORT}")).await?;
        client.variables(DEVICE).await
    }

    /// Starts what is missing and asks the device.
    pub async fn status(&self) -> CoreResult<UpsStatus> {
        let config = std::fs::read_to_string(self.dir.join("ups.conf"));
        let is_current = config.is_ok_and(|config| config == self.config());
        if is_current && let Ok(variables) = self.variables().await {
            return describe(&variables);
        }
        self.start().await?;
        // The server needs a moment to find the driver.
        let mut last = failed("it does not answer");
        for _ in 0..20 {
            match self.variables().await {
                Ok(variables) if variables.contains_key("ups.status") => {
                    return describe(&variables);
                }
                Ok(_) => {}
                Err(err) => last = err,
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(last)
    }

    /// Lets the device switch its outlets off in a moment, and on again when the power is back.
    pub async fn cut_outlets(&self) -> CoreResult<()> {
        let password = std::fs::read_to_string(self.dir.join("password"));
        let password = Zeroizing::new(password.map_err(failed)?);
        let mut client = Client::connect(&format!("127.0.0.1:{OWN_PORT}")).await?;
        client.ask(&format!("USERNAME {DEVICE}")).await?;
        client.ask(&format!("PASSWORD {}", *password)).await?;
        let command = format!("INSTCMD {DEVICE} shutdown.return");
        client.ask(&command).await.map(|_| ())
    }
}

/// Asks the server of another computer.
pub async fn ask_server(address: &str, name: &str) -> CoreResult<UpsStatus> {
    let has_port = match address.rsplit_once(':') {
        Some((host, port)) => {
            port.parse::<u16>().is_ok() && (!host.contains(':') || host.ends_with(']'))
        }
        None => false,
    };
    let address = if has_port {
        address.to_owned()
    } else if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{USUAL_PORT}")
    } else {
        format!("{address}:{USUAL_PORT}")
    };
    let mut client = Client::connect(&address).await?;
    describe(&client.variables(name).await?)
}

pub(crate) fn local(source: &UpsSource, dir: &Path) -> CoreResult<LocalUps> {
    source.validate()?;
    match source {
        UpsSource::Usb { driver } => Ok(LocalUps::new(dir.to_owned(), driver, "auto")),
        UpsSource::Server { .. } => Err(CoreError::Unsupported(
            "the UPS is not connected to this host".to_owned(),
        )),
    }
}

pub(crate) async fn status(source: &UpsSource, dir: &Path) -> CoreResult<UpsStatus> {
    source.validate()?;
    match source {
        UpsSource::Usb { .. } => local(source, dir)?.status().await,
        UpsSource::Server { address, name } => ask_server(address, name).await,
    }
}

pub(crate) async fn stop_all(dir: &Path) {
    LocalUps::new(dir.to_owned(), "", "").stop().await;
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    fn variables(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        let owned = entries.iter();
        owned
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn devices_are_understood() -> CoreResult<()> {
        let status = describe(&variables(&[
            ("ups.status", "OB DISCHRG LB"),
            ("battery.charge", "17.6"),
            ("battery.runtime", "240"),
            ("ups.load", "-1"),
            ("device.mfr", " EATON "),
            ("device.model", "Ellipse"),
        ]))?;
        assert_eq!(
            status,
            UpsStatus {
                on_battery: true,
                is_low: true,
                asks_to_end: false,
                charge_pct: Some(17),
                runtime_secs: Some(240),
                load_pct: None,
                model: Some("EATON Ellipse".to_owned()),
                needs_battery: false,
            }
        );
        let normal = describe(&variables(&[("ups.status", "OL CHRG RB")]))?;
        assert!(!normal.on_battery && !normal.is_low && normal.needs_battery);
        // `OBLB` and the like are not flags.
        assert!(!describe(&variables(&[("ups.status", "OBX")]))?.on_battery);
        assert!(describe(&variables(&[])).is_err());
        Ok(())
    }

    async fn answers(texts: &'static [&'static str]) -> CoreResult<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(failed)?;
        let address = listener.local_addr().map_err(failed)?.to_string();
        tokio::spawn(async move {
            for text in texts {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut lines = BufReader::new(&mut stream).lines();
                let _ = lines.next_line().await;
                let _ = stream.write_all(text.as_bytes()).await;
            }
        });
        Ok(address)
    }

    #[test]
    fn servers_answer_or_give_a_reason() -> CoreResult<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime.map_err(failed)?.block_on(async {
            let address = answers(&[
                "BEGIN LIST VAR ups\nVAR ups ups.status \"OL\"\nVAR ups battery.charge \"100\"\n\
                 END LIST VAR ups\n",
                "ERR UNKNOWN-UPS\n",
                "ERR DATA-STALE\n",
                "",
            ])
            .await?;
            assert_eq!(ask_server(&address, "ups").await?.charge_pct, Some(100));
            for reason in ["does not know", "device does not answer", "ended"] {
                let answer = ask_server(&address, "ups").await;
                assert!(answer.is_err_and(|err| err.to_string().contains(reason)));
            }
            Ok(())
        })
    }
}
