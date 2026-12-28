//! Opens real network drives. Needs root, Samba, and `smbclient`:
//!
//! ```text
//! cargo test -p whiter-host --test real_shares -- --ignored
//! ```

#![cfg(target_os = "linux")]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

use whiter_core::Share;
use whiter_host::{HostControl, LinuxHost, LinuxHostConfig, ShareConfig};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Runs commands on a network drive and returns what they print.
fn smb(share: &str, account: &str, commands: &str) -> std::io::Result<Result<String, String>> {
    let output = Command::new("smbclient")
        .args([
            &format!("//127.0.0.1/{share}"),
            "-U",
            account,
            "-c",
            commands,
        ])
        .output()?;
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    Ok(if output.status.success() && !text.contains("NT_STATUS") {
        Ok(text)
    } else {
        Err(text)
    })
}

fn share(name: &str, path: &Path, accounts: &[&str], read_only: bool) -> Share {
    Share {
        node: "a".to_owned(),
        name: name.to_owned(),
        project_id: "home".to_owned(),
        path: path.to_owned(),
        accounts: accounts.iter().map(|name| (*name).to_owned()).collect(),
        read_only,
    }
}

async fn check() -> TestResult {
    let dir = tempfile::Builder::new().prefix("ws").tempdir_in("/srv")?;
    let base = dir.path();
    std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o755))?;
    let films = base.join("mnt/Films 1");
    std::fs::create_dir_all(&films)?;
    std::fs::write(films.join("old.txt"), "old")?;
    let host = LinuxHost::new(LinuxHostConfig {
        data_dir: base.join("data"),
        fallback_name: "a".to_owned(),
        shares: ShareConfig {
            dir: base.join("own"),
            roots: vec![base.join("mnt")],
            state_dir: base.join("state"),
            runtime_dir: "/run/whiter-test-smb".into(),
        },
        ups_dir: base.join("ups"),
    });

    let all = ["wt-ann".to_owned(), "wt-bob".to_owned()];
    host.set_share_account("wt-ann", "first secret", &all[..1])
        .await?;
    host.set_share_account("wt-bob", "second %\"' secret", &all)
        .await?;
    let own = host.shared_folder("papers", None, false).await?;
    assert_eq!(own, base.join("own/papers"));
    let films = host.shared_folder("films", Some(&films), false).await?;
    let mut shares = vec![
        share("papers", &own, &["wt-ann", "wt-bob"], false),
        share("films", &films, &["wt-ann"], true),
        share("internal", &own, &[], false),
        share("gone", &base.join("mnt/gone"), &["wt-ann"], false),
    ];
    host.serve_shares(&shares).await?;

    let ann = "wt-ann%first secret";
    let bob = "wt-bob%second %\"' secret";
    let file = base.join("hello.txt");
    std::fs::write(&file, "hello")?;
    let put = format!("put {} hello.txt; mkdir sub; ls", file.display());
    let listing = smb("papers", ann, &put)??;
    assert!(
        listing.contains("hello.txt") && listing.contains("sub"),
        "{listing}"
    );
    // Everybody can go on with what somebody else has made, and so can programs of stacks.
    smb("papers", bob, "rename hello.txt sub/hi.txt")??;
    let hi = std::fs::metadata(own.join("sub/hi.txt"))?;
    assert_ne!(hi.uid(), 0);
    assert_eq!(hi.mode() & 0o666, 0o666, "{:o}", hi.mode());

    assert!(smb("films", ann, "ls")??.contains("old.txt"));
    let put = format!("put {} new.txt", file.display());
    for (share, account, commands) in [
        ("films", ann, put.as_str()),
        ("films", bob, "ls"),
        ("internal", ann, "ls"),
        ("gone", ann, "ls"),
        ("papers", "wt-ann%wrong secret", "ls"),
        ("papers", "%", "ls"),
        ("papers", "root%first secret", "ls"),
    ] {
        let answer = smb(share, account, commands)?;
        assert!(answer.is_err(), "{account} at {share}: {answer:?}");
    }

    // A second daemon takes over what the first one has started.
    host.serve_shares(&shares).await?;
    host.set_share_account("wt-ann", "third secret", &all)
        .await?;
    assert!(smb("papers", ann, "ls")?.is_err());
    smb("papers", "wt-ann%third secret", "ls")??;

    shares.retain(|share| share.name == "films");
    if let Some(films) = shares.first_mut() {
        films.read_only = false;
        host.shared_folder("films", Some(&films.path), true).await?;
    }
    host.serve_shares(&shares).await?;
    assert!(smb("papers", bob, "ls")?.is_err());
    smb("films", "wt-ann%third secret", &put)??;

    host.serve_shares(&[]).await?;
    assert!(smb("films", "wt-ann%third secret", "ls")?.is_err());
    host.delete_share_account("wt-ann", &all[1..]).await?;
    host.delete_share_account("wt-bob", &[]).await?;
    let left = Command::new("getent")
        .args(["passwd", "smb-wt-ann"])
        .output()?;
    assert!(left.stdout.is_empty());
    Ok(())
}

#[test]
#[ignore = "needs root and Samba"]
fn network_drives_open_only_for_their_accounts() -> TestResult {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build()?.block_on(check())
}
