//! Measures storage pools with `fio`.

use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use tracing::warn;
use whiter_core::{CoreError, CoreResult, PoolBenchmark};

use crate::path_text;
use crate::pool::Pool;
use crate::process::run_command;
use crate::volume::Volume;

const PREFIX: &str = "benchmark-";
const BYTES: u64 = 1024 * 1024 * 1024;
const PHASE_SECS: u32 = 5;
const TIMEOUT: Duration = Duration::from_secs(300);
const MIB: f64 = 1024.0 * 1024.0;

/// Name, kind of access, size of the blocks, and how many of them at a time. Writing comes first,
/// so that there is something to read.
const PHASES: [(&str, &str, &str, u32); 4] = [
    ("write", "write", "1M", 16),
    ("read", "read", "1M", 16),
    ("random-read", "randread", "4k", 32),
    ("random-write", "randwrite", "4k", 32),
];

impl Pool {
    pub async fn measure(&self) -> CoreResult<PoolBenchmark> {
        // Two at a time would only measure each other.
        let is_busy = || CoreError::Conflict("a measurement is running already".to_owned());
        let _turn = self.measuring().try_lock().map_err(|_| is_busy())?;
        for leftover in self.list(PREFIX).await? {
            self.delete(&leftover).await?;
        }
        let name = format!("{PREFIX}{}", std::process::id());
        let result = async {
            self.allocate(&name, BYTES).await?;
            run_fio(&self.volume(&name)).await
        }
        .await;
        if let Err(err) = self.delete(&name).await {
            warn!(volume = name, error = %err, "failed to remove the volume of a measurement");
        }
        result
    }
}

async fn run_fio(volume: &Volume) -> CoreResult<PoolBenchmark> {
    let mut command = Command::new("fio");
    command.args(["--output-format=json", "--direct=1", "--time_based"]);
    command.args([format!("--runtime={PHASE_SECS}"), format!("--size={BYTES}")]);
    // Random data, because some pools compress.
    command.args(["--refill_buffers", "--group_reporting"]);
    match volume {
        Volume::File(path) | Volume::Block(path) => {
            command.args([
                "--ioengine=libaio".to_owned(),
                // Colons separate files.
                format!("--filename={}", path_text(path)?.replace(':', "\\:")),
            ]);
        }
        Volume::Rbd {
            user, pool, image, ..
        } => {
            command.args([
                "--ioengine=rbd".to_owned(),
                format!("--clientname={user}"),
                format!("--pool={pool}"),
                format!("--rbdname={image}"),
            ]);
        }
    }
    for (name, kind, block, depth) in PHASES {
        command.args([
            format!("--name={name}"),
            "--stonewall".to_owned(),
            format!("--rw={kind}"),
            format!("--bs={block}"),
            format!("--iodepth={depth}"),
        ]);
    }
    let output = tokio::time::timeout(TIMEOUT, run_command(command, None))
        .await
        .map_err(|_| CoreError::Hypervisor("fio did not finish in time".to_owned()))??;
    parse(&output)
}

fn parse(output: &str) -> CoreResult<PoolBenchmark> {
    let strange = || CoreError::Hypervisor("fio has given a strange answer".to_owned());
    // Warnings can come before it.
    let start = output.find('{').ok_or_else(strange)?;
    let answer: Value =
        serde_json::from_str(output.get(start..).unwrap_or_default()).map_err(|_| strange())?;
    let number = |phase: &str, path: &str| {
        let jobs = answer.get("jobs")?.as_array()?;
        let job = jobs
            .iter()
            .find(|job| job.get("jobname").and_then(Value::as_str) == Some(phase));
        job?.pointer(path)?.as_f64()
    };
    let read = |phase: &str, path: &str| number(phase, path).ok_or_else(strange);
    const P99: &str = "clat_ns/percentile/99.000000";
    Ok(PoolBenchmark {
        sequential_read_mib_per_sec: read("read", "/read/bw_bytes")? / MIB,
        sequential_write_mib_per_sec: read("write", "/write/bw_bytes")? / MIB,
        random_read_iops: read("random-read", "/read/iops")?,
        random_write_iops: read("random-write", "/write/iops")?,
        random_read_p99_ms: read("random-read", &format!("/read/{P99}"))? / 1e6,
        random_write_p99_ms: read("random-write", &format!("/write/{P99}"))? / 1e6,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_of_fio_are_understood() -> CoreResult<()> {
        let output = r#"note: something
            {"jobs": [
              {"jobname": "write", "read": {"bw_bytes": 0}, "write": {"bw_bytes": 104857600}},
              {"jobname": "read", "read": {"bw_bytes": 209715200}},
              {"jobname": "random-read", "read": {"iops": 1000.5,
                "clat_ns": {"percentile": {"99.000000": 2500000}}}},
              {"jobname": "random-write", "write": {"iops": 500,
                "clat_ns": {"percentile": {"99.000000": 5000000}}}}
            ]}"#;
        let result = parse(output)?;
        assert_eq!(result.sequential_write_mib_per_sec, 100.0);
        assert_eq!(result.sequential_read_mib_per_sec, 200.0);
        assert_eq!(result.random_read_iops, 1000.5);
        assert_eq!(result.random_write_p99_ms, 5.0);
        assert!(parse("{}").is_err());
        assert!(parse("fio: error").is_err());
        Ok(())
    }
}
