//! Gives the program its icon on Windows.

fn main() {
    println!("cargo::rerun-if-changed=assets/brand/whiter.ico");
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/brand/whiter.ico");
        resource.set("ProductName", "WhiteR VE");
        resource.set("FileDescription", "WhiteR VE");
        if let Err(err) = resource.compile() {
            println!("cargo::warning=no icon: {err}");
        }
    }
}
