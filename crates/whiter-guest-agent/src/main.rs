//! `whiter-guest-agent [PORT]` — runs inside a Linux guest, as root.

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    const DEFAULT_PORT: &str = "/dev/virtio-ports/org.qemu.guest_agent.0";
    let port = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_PORT.into());
    whiter_guest_agent::linux::serve(std::path::Path::new(&port))?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!(
        "this agent only supports Linux; on Windows install the QEMU guest agent from virtio-win"
    )
}
