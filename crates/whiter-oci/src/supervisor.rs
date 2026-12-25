//! Keeps the services of a running stack going.
//!
//! Podman leaves restarts and health checks to systemd units, which do not exist for separate
//! storage and user namespaces. So every service has a task that starts it once its dependencies
//! allow it, watches its first process, checks its health, and restarts it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::process::Command;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use whiter_core::{CoreError, CoreResult};
use whiter_storage::process::{create_private_dir, remove_file, write_private};

use crate::compose::{Condition, HealthOptions, RestartPolicy, Service};
use crate::podman::Podman;
use crate::podman_args::CURRENT;

/// How often processes are looked at.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const FIRST_DELAY: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(60);
/// A service that ran this long is considered to work, so its next restart is immediate.
const STABLE_AFTER: Duration = Duration::from_secs(10);
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(30);
const HEALTH_RETRIES: u32 = 3;
/// Services that are not healthy yet are asked more often, because others may be waiting.
const START_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Waiting,
    Running,
    Restarting,
    Exited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Health {
    Starting,
    Healthy,
    Unhealthy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceState {
    pub(crate) phase: Phase,
    /// `None` without a health check.
    pub(crate) health: Option<Health>,
    pub(crate) container_id: Option<String>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) restarts: u32,
    pub(crate) error: Option<String>,
}

impl ServiceState {
    fn satisfies(&self, condition: Condition) -> bool {
        match condition {
            // Short tasks may have ended before anybody looked.
            Condition::Started => self.container_id.is_some(),
            Condition::Healthy => {
                self.phase == Phase::Running && matches!(self.health, None | Some(Health::Healthy))
            }
            Condition::CompletedSuccessfully => {
                self.phase == Phase::Exited && self.exit_code == Some(0) && self.error.is_none()
            }
        }
    }
}

/// Health check with all settings filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HealthTest {
    command: Vec<String>,
    interval: Duration,
    timeout: Duration,
    start_period: Duration,
    retries: u32,
}

impl HealthTest {
    /// Settings of the Compose file take precedence over those of the image.
    pub(crate) fn new(
        service: Option<&HealthOptions>,
        image: Option<&HealthOptions>,
    ) -> Option<Self> {
        let sources = [service, image];
        let time = |get: fn(&HealthOptions) -> Option<Duration>| {
            sources.iter().find_map(|options| get(options.as_ref()?))
        };
        let mut options = sources.iter().flatten();
        Some(Self {
            command: options.find_map(|options| options.test.clone())?,
            interval: time(|options| options.interval)
                .unwrap_or(HEALTH_INTERVAL)
                .max(POLL_INTERVAL),
            timeout: time(|options| options.timeout)
                .filter(|timeout| !timeout.is_zero())
                .unwrap_or(HEALTH_TIMEOUT),
            start_period: time(|options| options.start_period).unwrap_or_default(),
            retries: sources
                .iter()
                .find_map(|options| options.as_ref()?.retries)
                .unwrap_or(HEALTH_RETRIES)
                .max(1),
        })
    }
}

/// Where a stack keeps what its services need while they run.
#[derive(Debug)]
pub(crate) struct Environment {
    pub(crate) podman: Podman,
    /// One file per service that has been started since the stack was.
    pub(crate) started: PathBuf,
    /// Exists while the stack is isolated.
    pub(crate) isolation_marker: PathBuf,
    /// Held while a service starts, so that isolating a stack catches all of them.
    pub(crate) start_gate: Mutex<()>,
}

/// Running stack.
pub(crate) struct Supervisor {
    stop: watch::Sender<bool>,
    services: BTreeMap<String, watch::Receiver<ServiceState>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Supervisor {
    /// Starts all services, except those that are already running. Every service has to come
    /// after its dependencies.
    pub(crate) fn start(
        environment: &Arc<Environment>,
        services: Vec<(Service, Option<HealthTest>)>,
    ) -> CoreResult<Self> {
        create_private_dir(&environment.started)?;
        let (stop, stopped) = watch::channel(false);
        let mut supervisor = Self {
            stop,
            services: BTreeMap::new(),
            tasks: Vec::new(),
        };
        for (service, health) in services {
            let (state, receiver) = watch::channel(ServiceState {
                phase: Phase::Waiting,
                health: health.as_ref().map(|_| Health::Starting),
                container_id: None,
                exit_code: None,
                restarts: 0,
                error: None,
            });
            let dependencies = service
                .depends_on
                .iter()
                .filter_map(|(name, condition)| {
                    let state = supervisor.services.get(name)?.clone();
                    Some((*condition, state))
                })
                .collect();
            let task = Task {
                environment: Arc::clone(environment),
                container: format!("{CURRENT}{}", service.name),
                started: environment.started.join(&service.name),
                restart: service.restart,
                name: service.name.clone(),
                health,
                dependencies,
                state,
                stopped: stopped.clone(),
            };
            supervisor.services.insert(service.name, receiver);
            supervisor.tasks.push(tokio::spawn(task.run()));
        }
        Ok(supervisor)
    }

    pub(crate) fn state(&self, service: &str) -> Option<ServiceState> {
        self.services
            .get(service)
            .map(|state| state.borrow().clone())
    }

    /// Leaves the services running without supervision.
    pub(crate) async fn stop(self) {
        self.stop.send_replace(true);
        for task in self.tasks {
            if let Err(err) = task.await {
                warn!(error = %err, "the supervision of a service failed");
            }
        }
    }
}

struct Task {
    environment: Arc<Environment>,
    name: String,
    container: String,
    started: PathBuf,
    restart: RestartPolicy,
    health: Option<HealthTest>,
    dependencies: Vec<(Condition, watch::Receiver<ServiceState>)>,
    state: watch::Sender<ServiceState>,
    stopped: watch::Receiver<bool>,
}

/// The stack is being stopped or changed.
struct Stopped;

struct Process {
    container_id: String,
    pid: i32,
}

impl Task {
    async fn run(mut self) {
        // Without the error there would be nothing to see, and it is the regular end.
        let _ = self.supervise().await;
    }

    async fn supervise(&mut self) -> Result<(), Stopped> {
        let mut delay = FIRST_DELAY;
        // Services survive a restart of the daemon.
        let mut process = if self.started.exists() {
            Some(self.running_process().await)
        } else {
            self.wait_for_dependencies().await?;
            None
        };
        loop {
            let begin = Instant::now();
            let found = match process.take() {
                Some(found) => found,
                None => self.launch().await?.map(Some),
            };
            let outcome = match found {
                Ok(Some(process)) => {
                    self.state.send_modify(|state| {
                        state.phase = Phase::Running;
                        state.health = self.health.as_ref().map(|_| Health::Starting);
                        state.container_id = Some(process.container_id.clone());
                        state.exit_code = None;
                        state.error = None;
                    });
                    self.watch(&process).await?;
                    self.exit_code().await
                }
                Ok(None) => self.exit_code().await,
                Err(err) => Err(err),
            };
            if begin.elapsed() > STABLE_AFTER {
                delay = FIRST_DELAY;
            }
            let restarts = self.state.borrow().restarts;
            let again = match self.restart {
                RestartPolicy::No => false,
                RestartPolicy::Always => true,
                RestartPolicy::OnFailure { retries } => {
                    !matches!(outcome, Ok(0)) && retries.is_none_or(|limit| restarts < limit)
                }
            };
            info!(service = %self.name, ?outcome, again, "service ended");
            self.state.send_modify(|state| {
                state.phase = if again {
                    Phase::Restarting
                } else {
                    Phase::Exited
                };
                state.exit_code = outcome.as_ref().ok().copied();
                state.error = outcome.err().map(|err| err.to_string());
            });
            if !again {
                return Ok(());
            }
            self.pause(delay).await?;
            delay = (delay * 2).min(MAX_DELAY);
            self.state.send_modify(|state| state.restarts += 1);
        }
    }

    async fn pause(&mut self, duration: Duration) -> Result<(), Stopped> {
        tokio::select! {
            () = tokio::time::sleep(duration) => Ok(()),
            _ = self.stopped.wait_for(|stopped| *stopped) => Err(Stopped),
        }
    }

    async fn wait_for_dependencies(&mut self) -> Result<(), Stopped> {
        for (condition, state) in &mut self.dependencies {
            tokio::select! {
                // It fails if the other task is gone, which only happens at the end.
                result = state.wait_for(|state| state.satisfies(*condition)) => {
                    if result.is_err() {
                        return Err(Stopped);
                    }
                }
                _ = self.stopped.wait_for(|stopped| *stopped) => return Err(Stopped),
            }
        }
        Ok(())
    }

    /// Starts the container, unless the stack is isolated.
    async fn launch(&mut self) -> Result<CoreResult<Process>, Stopped> {
        let environment = Arc::clone(&self.environment);
        let _gate = loop {
            let gate = environment.start_gate.lock().await;
            if !environment.isolation_marker.exists() {
                break gate;
            }
            drop(gate);
            self.pause(POLL_INTERVAL).await?;
        };
        if *self.stopped.borrow() {
            return Err(Stopped);
        }
        Ok(self.start_container().await)
    }

    async fn start_container(&self) -> CoreResult<Process> {
        write_private(&self.started, b"")?;
        let podman = &self.environment.podman;
        podman.run(&["start", &self.container]).await?;
        // It may already have ended, which is not a mistake by itself.
        let container = podman.container(&self.container).await?;
        Ok(Process {
            container_id: container.id,
            pid: container.pid.unwrap_or(0),
        })
    }

    async fn running_process(&self) -> CoreResult<Option<Process>> {
        let container = self.environment.podman.container(&self.container).await?;
        Ok(container.pid.map(|pid| Process {
            container_id: container.id,
            pid,
        }))
    }

    async fn exit_code(&self) -> CoreResult<i32> {
        let podman = &self.environment.podman;
        // Also waits until Podman has cleaned up behind the container.
        let output = podman.run(&["wait", &self.container]).await?;
        output
            .trim()
            .parse()
            .map_err(|_| CoreError::Hypervisor("podman reports no exit code".to_owned()))
    }

    /// Returns when the process has ended.
    async fn watch(&mut self, process: &Process) -> Result<(), Stopped> {
        let begin = Instant::now();
        let mut failures = 0;
        let mut next_check = begin;
        let mut last_counted = begin;
        while is_alive(process) {
            self.pause(POLL_INTERVAL).await?;
            let Some(health) = self.health.clone() else {
                continue;
            };
            if Instant::now() < next_check || !is_alive(process) {
                continue;
            }
            let pid_file = self.started.with_extension("health.pid");
            let is_healthy = tokio::select! {
                result = check_health(&process.container_id, &health, &pid_file) => result,
                _ = self.stopped.wait_for(|stopped| *stopped) => return Err(Stopped),
            };
            let now = Instant::now();
            let previous = self.state.borrow().health;
            let current = if is_healthy {
                failures = 0;
                Health::Healthy
            } else {
                // The extra checks of a starting service do not count.
                if begin.elapsed() >= health.start_period
                    && now.duration_since(last_counted) >= health.interval
                {
                    failures += 1;
                    last_counted = now;
                }
                match previous {
                    _ if failures >= health.retries => Health::Unhealthy,
                    Some(previous) => previous,
                    None => Health::Starting,
                }
            };
            if previous != Some(current) {
                info!(service = %self.name, health = ?current, "health changed");
                self.state.send_modify(|state| state.health = Some(current));
            }
            next_check = now
                + if current == Health::Starting {
                    health.interval.min(START_INTERVAL)
                } else {
                    health.interval
                };
        }
        Ok(())
    }
}

async fn check_health(container_id: &str, health: &HealthTest, pid_file: &Path) -> bool {
    let mut command = exec_command(container_id, pid_file);
    command
        .args(&health.command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let is_healthy = match command.spawn() {
        Ok(mut child) => match tokio::time::timeout(health.timeout, child.wait()).await {
            Ok(status) => status.is_ok_and(|status| status.success()),
            Err(_) => {
                end_process(container_id, pid_file);
                false
            }
        },
        Err(err) => {
            warn!(error = %err, "failed to run a health check");
            false
        }
    };
    let _ = remove_file(pid_file);
    is_healthy
}

/// Arguments for a program in a running container, with its settings but without a way to gain
/// more rights.
pub(crate) const EXEC: [&str; 4] = ["--root", "/run/crun", "exec", "--no-new-privs"];

fn exec_command(container_id: &str, pid_file: &Path) -> Command {
    let mut command = Command::new("crun");
    command
        .args(EXEC)
        .arg("--pid-file")
        .arg(pid_file)
        .arg(container_id);
    command
}

/// Whether a process belongs to a container, and not to something that got its id later.
fn is_member(container_id: &str, pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .is_ok_and(|groups| groups.contains(container_id))
}

fn is_alive(process: &Process) -> bool {
    is_member(&process.container_id, process.pid)
}

/// Ending `crun` does not end what it has started in the container.
fn end_process(container_id: &str, pid_file: &Path) {
    let pid = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse().ok());
    if let Some(pid) = pid.filter(|pid| *pid > 1 && is_member(container_id, *pid)) {
        let pid = nix::unistd::Pid::from_raw(pid);
        let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_settings_are_merged() {
        let image = HealthOptions {
            test: Some(vec!["ping".to_owned()]),
            interval: Some(Duration::from_secs(5)),
            retries: Some(7),
            ..HealthOptions::default()
        };
        let service = HealthOptions {
            interval: Some(Duration::from_secs(9)),
            start_period: Some(Duration::from_secs(60)),
            ..HealthOptions::default()
        };
        let expected = HealthTest {
            command: vec!["ping".to_owned()],
            interval: Duration::from_secs(9),
            timeout: HEALTH_TIMEOUT,
            start_period: Duration::from_secs(60),
            retries: 7,
        };
        assert_eq!(
            HealthTest::new(Some(&service), Some(&image)),
            Some(expected)
        );
        // Nothing says how to check.
        assert_eq!(HealthTest::new(Some(&service), None), None);
        assert_eq!(HealthTest::new(None, None), None);
    }

    #[test]
    fn conditions_need_the_right_state() {
        let state = |phase, health, exit_code: Option<i32>| ServiceState {
            phase,
            health,
            container_id: (phase == Phase::Running || exit_code.is_some())
                .then(|| "abc".to_owned()),
            exit_code,
            restarts: 0,
            error: None,
        };
        let starting = state(Phase::Running, Some(Health::Starting), None);
        assert!(starting.satisfies(Condition::Started));
        assert!(!starting.satisfies(Condition::Healthy));
        assert!(state(Phase::Running, None, None).satisfies(Condition::Healthy));
        assert!(state(Phase::Exited, None, Some(0)).satisfies(Condition::CompletedSuccessfully));
        assert!(!state(Phase::Exited, None, Some(1)).satisfies(Condition::CompletedSuccessfully));
        assert!(state(Phase::Exited, None, Some(1)).satisfies(Condition::Started));
        assert!(!state(Phase::Exited, None, None).satisfies(Condition::Started));
    }
}
