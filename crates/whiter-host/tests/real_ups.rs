//! Asks real programs of Network UPS Tools about a device that only exists in a file. Needs root
//! and the packages `nut-server` and `nut-client`:
//!
//! ```text
//! cargo test -p whiter-host --test real_ups -- --ignored
//! ```

#![cfg(target_os = "linux")]

use std::time::Duration;

use whiter_core::UpsStatus;
use whiter_host::{LocalUps, ask_server};

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn until(
    ups: &LocalUps,
    accept: impl Fn(&UpsStatus) -> bool,
) -> Result<UpsStatus, Box<dyn std::error::Error>> {
    for _ in 0..60 {
        let status = ups.status().await?;
        if accept(&status) {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(format!("still {:?}", ups.status().await?).into())
}

async fn check() -> TestResult {
    let dir = tempfile::Builder::new().prefix("wu").tempdir_in("/run")?;
    let device = dir.path().join("device.dev");
    let describe = |status: &str, charge: u8| {
        let text = format!(
            "battery.charge: {charge}\nbattery.runtime: 1200\nups.load: 12\n\
             device.model: Test\nups.status: {status}\n"
        );
        std::fs::write(&device, text)
    };
    describe("OL", 100)?;
    let port = device.to_str().ok_or("not text")?;
    let ups = LocalUps::new(dir.path().join("run"), "dummy-ups", port);
    // The driver reads the file line by line, over and over.
    let status = until(&ups, |status| status.model.is_some()).await?;
    assert!(!status.on_battery);
    assert_eq!((status.charge_pct, status.load_pct), (Some(100), Some(12)));
    assert_eq!(status.runtime_secs, Some(1200));

    // Another program at the usual place would get the same answers.
    let status = ask_server("127.0.0.1:3494", "whiter").await?;
    assert_eq!(status.charge_pct, Some(100));
    assert!(ask_server("127.0.0.1:3494", "other").await.is_err());
    assert!(ask_server("127.0.0.1:9", "whiter").await.is_err());

    describe("OB LB", 7)?;
    let changed = until(&ups, |status| status.is_low).await?;
    assert!(changed.on_battery && changed.is_low, "{changed:?}");
    assert_eq!(changed.charge_pct, Some(7));

    // What has ended starts again by itself.
    ups.stop().await;
    assert!(ask_server("127.0.0.1:3494", "whiter").await.is_err());
    until(&ups, |status| status.on_battery).await?;
    // This device has no outlets, but the server knows who is asking.
    let refused = ups.cut_outlets().await.err().map(|err| err.to_string());
    let refused = refused.ok_or("it cannot do that")?;
    assert!(refused.contains("CMD-NOT-SUPPORTED"), "{refused}");
    ups.stop().await;
    Ok(())
}

#[test]
#[ignore = "needs root and Network UPS Tools"]
fn a_device_is_watched() -> TestResult {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build()?.block_on(check())
}
