//! Helpers for tests with real containers, included by the crates that need them.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use uuid::Uuid;
use whiter_core::{
    BoxedStream, CoreError, CoreResult, HypervisorBackend, MigrationLink, Progress, TerminalInput,
    TerminalRequest, TerminalSession, Workload, WorkloadKeys,
};
use zeroize::Zeroizing;

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

/// How long anything may take.
pub const WAIT: Duration = Duration::from_secs(40);

#[derive(Default)]
pub struct Keys(Mutex<HashMap<Uuid, String>>);

impl WorkloadKeys for Keys {
    fn create_workload_key(&self, id: Uuid) -> CoreResult<Zeroizing<String>> {
        let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.insert(id, key.clone());
        Ok(Zeroizing::new(key))
    }

    fn workload_key(&self, id: Uuid) -> CoreResult<Zeroizing<String>> {
        let keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let key = keys.get(&id).cloned().map(Zeroizing::new);
        key.ok_or_else(|| CoreError::NotFound("key".to_owned()))
    }
}

/// Connects two backends directly instead of through a network.
pub struct Direct<B> {
    pub to: Arc<B>,
    pub vmid: u32,
    pub id: Uuid,
}

#[async_trait]
impl<B: HypervisorBackend> MigrationLink for Direct<B> {
    async fn connect(&self, channel: &str) -> CoreResult<BoxedStream> {
        self.to
            .open_migration_channel(self.vmid, self.id, channel)
            .await
    }
}

/// Everything two hosts do for a workload that moves, up to where the first one forgets it.
pub async fn hand_over<B: HypervisorBackend + 'static>(
    from: &B,
    to: &Arc<B>,
    workload: &Workload,
) -> TestResult {
    let offer = from.offer_migration(workload.vmid, workload.id).await?;
    let offer = serde_json::from_slice(&serde_json::to_vec(&offer)?)?;
    to.accept_migration(&offer).await?;
    let link = Direct {
        to: Arc::clone(to),
        vmid: workload.vmid,
        id: workload.id,
    };
    let progress = Arc::new(Progress::default());
    from.send_migration(&offer, Arc::new(link), Arc::clone(&progress))
        .await?;
    assert_eq!(progress.done(), progress.total());
    // A daemon that is restarted in the middle does it again.
    to.finish_migration(workload).await?;
    to.finish_migration(workload).await?;
    to.define_workload(workload).await?;
    assert_eq!(to.traces().await?, [(workload.vmid, workload.id)]);
    Ok(())
}

/// Everything two hosts do for a copy that becomes a workload of the second one. The first one
/// keeps its own.
#[allow(dead_code, reason = "not every test needs it")]
pub async fn copy<B: HypervisorBackend>(from: &B, to: &B, workload: &Workload) -> TestResult {
    let (vmid, id) = (workload.vmid, workload.id);
    let mut offer = from.begin_export(vmid, id).await?;
    offer.restored = true;
    to.accept_migration(&offer).await?;
    for disk in &offer.disks {
        let mut content = from.open_export(vmid, id, &disk.id).await?;
        let mut restored = to.open_restore(vmid, id, &disk.id).await?;
        assert_eq!(content.size(), restored.size());
        let mut buffer = vec![0; 4 << 20];
        for offset in (0..content.size()).step_by(buffer.len()) {
            content.read(offset, &mut buffer).await?;
            if buffer.iter().any(|byte| *byte != 0) {
                restored.write(offset, &buffer).await?;
            }
        }
        content.finish().await?;
        restored.finish().await?;
    }
    from.end_export(vmid, id).await?;
    to.finish_migration(workload).await?;
    Ok(to.define_workload(workload).await?)
}

pub fn run(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(test)
}

pub struct Shell {
    pub session: TerminalSession,
    commands: u32,
    /// Output that no command has asked for.
    unread: String,
}

impl Shell {
    pub async fn open(
        backend: &dyn HypervisorBackend,
        workload: &Workload,
        service: Option<&str>,
    ) -> CoreResult<Self> {
        let request = TerminalRequest {
            service: service.map(str::to_owned),
            cols: 200,
            rows: 50,
        };
        let session = backend
            .open_terminal(workload.vmid, workload.id, &request)
            .await?;
        Ok(Self {
            session,
            commands: 0,
            unread: String::new(),
        })
    }

    /// Like [`Shell::open`] for a container that may still be starting.
    #[allow(dead_code, reason = "not every test needs it")]
    pub async fn open_when_ready(
        backend: &dyn HypervisorBackend,
        workload: &Workload,
        service: Option<&str>,
    ) -> CoreResult<Self> {
        let started = Instant::now();
        loop {
            match Self::open(backend, workload, service).await {
                Err(CoreError::Conflict(_)) if started.elapsed() < WAIT => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                result => return result,
            }
        }
    }

    /// Types something without waiting for what comes of it.
    #[allow(dead_code, reason = "not every test needs it")]
    pub async fn type_only(&mut self, text: &str) -> TestResult {
        self.wait_for_prompt().await?;
        let data = TerminalInput::Data(text.as_bytes().to_vec());
        Ok(self.session.input.send(data).await?)
    }

    /// Waits for the prompt, because BusyBox drops what is typed before it.
    async fn wait_for_prompt(&mut self) -> TestResult {
        loop {
            let patience = if self.unread.contains("# ") {
                Duration::from_millis(100)
            } else {
                WAIT
            };
            match tokio::time::timeout(patience, self.session.output.recv()).await {
                Ok(Some(data)) => self.unread.push_str(&String::from_utf8_lossy(&data)),
                Ok(None) => return Err(format!("the shell ended: {}", self.unread).into()),
                Err(_) if self.unread.contains("# ") => return Ok(()),
                Err(_) => return Err(format!("no prompt: {}", self.unread).into()),
            }
        }
    }

    /// Output of a command. The marker is split, so that its echo does not count.
    pub async fn run(&mut self, command: &str) -> Result<String, Box<dyn std::error::Error>> {
        self.wait_for_prompt().await?;
        self.commands += 1;
        let number = self.commands;
        let line = format!("echo 'be''gin{number}'; {command}; echo 'en''d{number}'\n");
        self.session
            .input
            .send(TerminalInput::Data(line.into_bytes()))
            .await?;
        let (begin, end) = (format!("begin{number}\n"), format!("end{number}\n"));
        let mut seen = String::new();
        loop {
            if let Some((_, rest)) = seen.split_once(&begin)
                && let Some((output, unread)) = rest.split_once(&end)
            {
                self.unread = unread.to_owned();
                return Ok(output.trim_end().to_owned());
            }
            match tokio::time::timeout(WAIT, self.session.output.recv()).await {
                Ok(Some(data)) => seen.push_str(&String::from_utf8_lossy(&data).replace('\r', "")),
                Ok(None) => return Err(format!("{command}: the shell ended: {seen}").into()),
                Err(_) => return Err(format!("{command}: no answer: {seen}").into()),
            }
        }
    }

    /// Repeats a command until its output is accepted.
    pub async fn wait(
        &mut self,
        command: &str,
        accept: impl Fn(&str) -> bool,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let started = Instant::now();
        loop {
            let output = self.run(command).await?;
            if accept(&output) {
                return Ok(output);
            }
            if started.elapsed() > WAIT {
                return Err(format!("{command}: still {output}").into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}
