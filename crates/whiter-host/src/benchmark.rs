//! Measures the network between two hosts with `iperf3`.

use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::process::Command;
use tracing::warn;
use whiter_core::{CoreError, CoreResult};

use crate::command::output;

const TEST_SECS: u32 = 5;
/// Includes the time until the other host calls.
const SERVE_TIMEOUT: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(45);
const START_ATTEMPTS: u32 = 20;
const START_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NetworkBenchmark {
    pub sent_mbit_per_sec: f64,
    pub received_mbit_per_sec: f64,
    /// Packets that had to be sent again.
    pub retransmissions: u64,
    pub round_trip_ms: f64,
}

/// Waits for one measurement in the background and returns the port for it.
pub(crate) async fn serve(address: IpAddr) -> CoreResult<u16> {
    let failed = |err: std::io::Error| {
        CoreError::Hypervisor(format!("failed to prepare a measurement: {err}"))
    };
    // A port that is free now, chosen by the system.
    let probe = TcpListener::bind((address, 0)).await.map_err(failed)?;
    let port = probe.local_addr().map_err(failed)?.port();
    drop(probe);
    let mut child = Command::new("iperf3")
        .args(["--server", "--one-off", "--bind", &address.to_string()])
        .args(["--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => {
                CoreError::Unsupported("iperf3 is not installed on this host".to_owned())
            }
            _ => failed(err),
        })?;
    for _ in 0..START_ATTEMPTS {
        // Trying to connect would already count as the measurement.
        if TcpListener::bind((address, port)).await.is_err() {
            break;
        }
        tokio::time::sleep(START_POLL).await;
    }
    tokio::spawn(async move {
        // Nobody may use it later.
        if tokio::time::timeout(SERVE_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            warn!("no other host came to measure the network");
            let _ = child.kill().await;
        }
    });
    Ok(port)
}

pub(crate) async fn measure(target: SocketAddr) -> CoreResult<NetworkBenchmark> {
    let mut command = Command::new("iperf3");
    command.args(["--json", "--client", &target.ip().to_string()]);
    command.args(["--port", &target.port().to_string()]);
    command.args([
        "--time",
        &TEST_SECS.to_string(),
        "--connect-timeout",
        "5000",
    ]);
    // Errors are part of what it prints.
    let answer = output(&mut command, TIMEOUT).await?;
    parse(&answer.stdout)
}

fn parse(text: &str) -> CoreResult<NetworkBenchmark> {
    let strange = || CoreError::Hypervisor("iperf3 has given a strange answer".to_owned());
    let answer: Value = serde_json::from_str(text).map_err(|_| strange())?;
    if let Some(reason) = answer.get("error").and_then(Value::as_str) {
        return Err(CoreError::Unavailable(format!("iperf3 failed: {reason}")));
    }
    let number = |path: &str| answer.pointer(path).and_then(Value::as_f64);
    let speed = |path: &str| number(path).map(|bits| bits / 1e6).ok_or_else(strange);
    let retransmissions = answer.pointer("/end/sum_sent/retransmits");
    Ok(NetworkBenchmark {
        sent_mbit_per_sec: speed("/end/sum_sent/bits_per_second")?,
        received_mbit_per_sec: speed("/end/sum_received/bits_per_second")?,
        retransmissions: retransmissions.and_then(Value::as_u64).unwrap_or_default(),
        round_trip_ms: number("/end/streams/0/sender/mean_rtt").unwrap_or_default() / 1000.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_of_iperf_are_understood() -> CoreResult<()> {
        let text = r#"{"end": {
            "streams": [{"sender": {"mean_rtt": 250}}],
            "sum_sent": {"bits_per_second": 9.4e9, "retransmits": 3},
            "sum_received": {"bits_per_second": 9.3e9}}}"#;
        let result = parse(text)?;
        assert_eq!(
            (result.sent_mbit_per_sec, result.retransmissions),
            (9400.0, 3)
        );
        assert_eq!(result.round_trip_ms, 0.25);
        let failed = parse(r#"{"error": "unable to connect"}"#);
        assert!(failed.is_err_and(|err| err.to_string().contains("unable to connect")));
        assert!(parse("").is_err());
        Ok(())
    }
}
