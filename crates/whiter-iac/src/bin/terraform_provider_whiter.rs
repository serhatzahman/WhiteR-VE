//! Provider for Terraform and OpenTofu.

#![forbid(unsafe_code)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(whiter_iac::provider::serve())?;
    Ok(())
}
