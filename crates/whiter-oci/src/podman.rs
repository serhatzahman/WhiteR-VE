//! Runs Podman with separate storage and settings for every stack.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use whiter_container::disk::remove_dir;
use whiter_core::{CoreError, CoreResult};
use whiter_storage::path_text;
use whiter_storage::process::{create_private_dir, run_command, write_private};

use crate::compose::HealthOptions;

const PROGRAM: &str = "podman";
const SEARCH_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Large images over slow connections take their time, but nothing may block a stack forever.
const PULL_TIMEOUT: Duration = Duration::from_secs(3600);
const TIMEOUT: Duration = Duration::from_secs(600);

/// Podman for one stack. It does not share anything with the Podman of the host or that of other
/// stacks: images, containers, and networks are only visible in here.
#[derive(Debug, Clone)]
pub(crate) struct Podman {
    /// On the disk of the stack.
    pub(crate) storage: PathBuf,
    /// Emptied when the host restarts.
    pub(crate) runtime: PathBuf,
    pub(crate) networks: PathBuf,
    /// Every user can pass through it, because Podman shows a new container its files below here.
    /// The mounts are visible only to the container, so stacks can share the directory.
    pub(crate) mounts: PathBuf,
}

/// What an image says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ImageInfo {
    pub(crate) id: String,
    pub(crate) volumes: BTreeSet<String>,
    pub(crate) health: Option<HealthOptions>,
    /// Names in registries, each with the digest it had there.
    pub(crate) origins: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainerInfo {
    pub(crate) id: String,
    /// Process id of the first process, if the container is running.
    pub(crate) pid: Option<i32>,
    pub(crate) exit_code: i32,
}

impl Podman {
    fn config_file(&self) -> PathBuf {
        self.runtime.join("containers.conf")
    }

    /// On the disk of the stack too, so that images cannot fill up the host.
    fn downloads(&self) -> PathBuf {
        self.storage.with_file_name("downloads")
    }

    /// One directory per volume, by name.
    pub(crate) fn volumes(&self) -> PathBuf {
        self.storage.join("volumes")
    }

    /// Podman leaves its temporary files behind when it is interrupted.
    pub(crate) fn clear_downloads(&self) -> CoreResult<()> {
        remove_dir(&self.downloads())?;
        create_private_dir(&self.downloads())
    }

    /// Writes the settings, which replace those of the host.
    pub(crate) fn prepare(&self) -> CoreResult<()> {
        create_private_dir(&self.runtime)?;
        create_private_dir(&self.networks)?;
        self.clear_downloads()?;
        let runtime = path_text(&self.runtime)?;
        let networks = path_text(&self.networks)?;
        // Paths were checked for special characters.
        let config = format!(
            "[engine]\n\
             cgroup_manager = \"cgroupfs\"\n\
             events_logger = \"none\"\n\
             lock_type = \"file\"\n\
             runtime = \"crun\"\n\
             tmp_dir = \"{runtime}/libpod\"\n\
             [network]\n\
             network_backend = \"netavark\"\n\
             network_config_dir = \"{networks}\"\n"
        );
        write_private(&self.config_file(), config.as_bytes())
    }

    pub(crate) async fn run(&self, args: &[&str]) -> CoreResult<String> {
        self.run_with(args, None, TIMEOUT, &self.mounts).await
    }

    async fn run_with(
        &self,
        args: &[&str],
        input: Option<&str>,
        timeout: Duration,
        temporary: &Path,
    ) -> CoreResult<String> {
        let mut command = Command::new(PROGRAM);
        command
            .env_clear()
            .env("PATH", SEARCH_PATH)
            .env("HOME", "/root")
            .env("CONTAINERS_CONF", self.config_file())
            .env("TMPDIR", temporary)
            .args(["--root", path_text(&self.storage)?])
            .args(["--runroot", path_text(&self.runtime.join("root"))?])
            .args(args);
        match tokio::time::timeout(timeout, run_command(command, input)).await {
            Ok(result) => result,
            Err(_) => Err(CoreError::Hypervisor(format!(
                "podman {} did not finish in time",
                args.first().copied().unwrap_or_default()
            ))),
        }
    }

    async fn json(&self, args: &[&str]) -> CoreResult<Value> {
        let output = self.run(args).await?;
        serde_json::from_str(&output)
            .map_err(|err| CoreError::Hypervisor(format!("unexpected output of podman: {err}")))
    }

    /// `None` if the image is not there.
    pub(crate) async fn image(&self, reference: &str) -> CoreResult<Option<ImageInfo>> {
        match self.json(&["image", "inspect", reference]).await {
            Ok(output) => image_info(&output).map(Some).ok_or_else(|| {
                CoreError::Hypervisor(format!("podman reports no details of {reference}"))
            }),
            Err(CoreError::Hypervisor(reason)) if reason.contains("image not known") => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(crate) async fn pull(&self, reference: &str, logins: &Path) -> CoreResult<()> {
        let logins = format!("--authfile={}", path_text(logins)?);
        let args = ["pull", "--quiet", &logins, reference];
        self.fetch(&args).await
    }

    pub(crate) async fn load(&self, archive: &Path) -> CoreResult<()> {
        let input = format!("--input={}", path_text(archive)?);
        let args = ["load", "--quiet", &input];
        self.fetch(&args).await
    }

    async fn fetch(&self, args: &[&str]) -> CoreResult<()> {
        self.run_with(args, None, PULL_TIMEOUT, &self.downloads())
            .await
            .map(|_| ())
    }

    pub(crate) async fn create_secret(&self, name: &str, content: &str) -> CoreResult<()> {
        let args = ["secret", "create", name, "-"];
        self.run_with(&args, Some(content), TIMEOUT, &self.mounts)
            .await
            .map(|_| ())
    }

    /// Names of all objects of a kind, such as `volume`.
    pub(crate) async fn names(&self, kind: &str) -> CoreResult<BTreeSet<String>> {
        let output = self.run(&[kind, "ls", "--format", "{{.Name}}"]).await?;
        Ok(output.lines().map(str::to_owned).collect())
    }

    /// Value of a label by name of the container.
    pub(crate) async fn containers(&self, label: &str) -> CoreResult<BTreeMap<String, String>> {
        let output = self.json(&["ps", "--all", "--format", "json"]).await?;
        let containers = output.as_array().into_iter().flatten();
        Ok(containers
            .filter_map(|container| {
                let name = container.pointer("/Names/0")?.as_str()?;
                let label = container.get("Labels").and_then(|labels| labels.get(label));
                let label = label.and_then(Value::as_str).unwrap_or_default();
                Some((name.to_owned(), label.to_owned()))
            })
            .collect())
    }

    pub(crate) async fn container(&self, name: &str) -> CoreResult<ContainerInfo> {
        let output = self.json(&["container", "inspect", name]).await?;
        container_info(&output)
            .ok_or_else(|| CoreError::Hypervisor(format!("podman reports no state of {name}")))
    }
}

/// Podman reports durations in nanoseconds, with zero for what is not set.
fn image_info(output: &Value) -> Option<ImageInfo> {
    let image = output.get(0)?;
    let volumes = image.pointer("/Config/Volumes").and_then(Value::as_object);
    // The name differs between versions.
    let health = ["Healthcheck", "HealthCheck"]
        .iter()
        .find_map(|name| image.get(name).filter(|health| health.is_object()));
    let origins = image.get("RepoDigests").and_then(Value::as_array);
    let origins = origins.into_iter();
    let text = |origin: &Value| origin.as_str().map(str::to_owned);
    Some(ImageInfo {
        id: image.get("Id")?.as_str()?.to_owned(),
        volumes: volumes
            .map(|volumes| volumes.keys().cloned().collect())
            .unwrap_or_default(),
        health: health.and_then(health_options),
        origins: origins.flatten().filter_map(text).collect(),
    })
}

fn health_options(health: &Value) -> Option<HealthOptions> {
    let test = health.get("Test")?.as_array()?;
    let mut words = test
        .iter()
        .filter_map(|word| word.as_str().map(str::to_owned));
    let command: Vec<String> = match words.next()?.as_str() {
        "CMD" => words.collect(),
        "CMD-SHELL" => ["/bin/sh", "-c"]
            .map(str::to_owned)
            .into_iter()
            .chain(words)
            .collect(),
        _ => return None,
    };
    let number = |name: &str| health.get(name)?.as_u64().filter(|number| *number > 0);
    let time = |name| number(name).map(Duration::from_nanos);
    Some(HealthOptions {
        test: Some(command).filter(|command| !command.is_empty()),
        interval: time("Interval"),
        timeout: time("Timeout"),
        start_period: time("StartPeriod"),
        retries: number("Retries").and_then(|number| u32::try_from(number).ok()),
    })
}

fn container_info(output: &Value) -> Option<ContainerInfo> {
    let container = output.get(0)?;
    let state = container.get("State")?;
    let number = |name: &str| i32::try_from(state.get(name)?.as_i64()?).ok();
    let is_running = state.get("Running")?.as_bool()?;
    Some(ContainerInfo {
        id: container.get("Id")?.as_str()?.to_owned(),
        pid: number("Pid").filter(|pid| is_running && *pid > 1),
        exit_code: number("ExitCode")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_describe_their_volumes_and_health() -> Result<(), serde_json::Error> {
        let output = serde_json::from_str(
            r#"[{"Id": "abc", "Config": {"Volumes": {"/data": {}}},
                "RepoDigests": ["docker.io/library/redis@sha256:12"],
                "HealthCheck": {"Test": ["CMD-SHELL", "ping || exit 1"],
                                "Interval": 5000000000, "Retries": 2}}]"#,
        )?;
        let expected = ImageInfo {
            id: "abc".to_owned(),
            volumes: BTreeSet::from(["/data".to_owned()]),
            origins: BTreeSet::from(["docker.io/library/redis@sha256:12".to_owned()]),
            health: Some(HealthOptions {
                test: Some(
                    ["/bin/sh", "-c", "ping || exit 1"]
                        .map(str::to_owned)
                        .into(),
                ),
                interval: Some(Duration::from_secs(5)),
                retries: Some(2),
                ..HealthOptions::default()
            }),
        };
        assert_eq!(image_info(&output), Some(expected));

        let plain = serde_json::from_str(r#"[{"Id": "x", "Config": {}, "Healthcheck": null}]"#)?;
        let health = image_info(&plain).map(|info| info.health);
        assert_eq!(health, Some(None));
        Ok(())
    }

    #[test]
    fn stopped_containers_have_no_process() -> Result<(), serde_json::Error> {
        let output = serde_json::from_str(
            r#"[{"Id": "abc", "State": {"Running": false, "Pid": 0, "ExitCode": 137}}]"#,
        )?;
        let info = container_info(&output);
        assert_eq!(
            info.map(|info| (info.pid, info.exit_code)),
            Some((None, 137))
        );
        Ok(())
    }
}
