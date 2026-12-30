# Development

[Türkçe](Gelistirme.md)

## Structure

| Directory | Contents |
| --- | --- |
| `crates/whiter-daemon`, `whiter-api`, `whiter-core`, `whiter-audit` | The daemon `whiterd`, its API, the database, and the signed audit log |
| `crates/whiter-kvm`, `whiter-lxc`, `whiter-oci`, `whiter-container`, `whiter-guest-agent` | Virtual machines, system containers, Compose stacks |
| `crates/whiter-storage`, `whiter-backup`, `whiter-migrate` | Storage pools, backups, imports, and the catalog |
| `crates/whiter-net`, `whiter-proxy` | Networks, firewall, WireGuard, Tailscale, reverse proxy |
| `crates/whiter-cluster`, `whiter-ha`, `whiter-host` | Cluster, high availability, updates and sensors of hosts |
| `crates/whiter-installer`, `scripts/iso` | The installer and what else is on the installation ISO |
| `scripts/server`, `scripts/systemd` | What the package for hosts does when it is installed, and its services |
| `crates/whiter-cli`, `whiter-iac`, `whiter-mcp` | `whiterctl`, the Terraform provider, the MCP server |
| `crates/whiter-client`, `whiter-console`, `whiter-ffi` | What the apps share |
| `crates/whiter-web` | The web interface |
| `apps/desktop`, `apps/android` | The apps |

## Rules

The project has no web view and no Go. The [web interface](Web-Interface.md) in `crates/whiter-web` is written by hand without a build step, and `whiterd` contains its files. Production code and tests do not use `.unwrap()` or `.expect()`, and `unsafe` is only for interfaces of the operating system. [`whiter-rules.md`](https://github.com/serhatzahman/WhiteR-VE/blob/master/.agent/rules/whiter-rules.md) has all rules, and [`.agent/workflows`](https://github.com/serhatzahman/WhiteR-VE/tree/master/.agent/workflows) the architecture, the design, and the roadmap. They are also written for coding assistants, which [`PHASE_1_PROMPT.md`](https://github.com/serhatzahman/WhiteR-VE/blob/master/PHASE_1_PROMPT.md) once started.

## Checks before every change

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd apps/android && ./gradlew testDebugUnitTest assembleDebug lintDebug
```

These run on Windows and Linux without any preparation. Tests that need root, KVM, or real services are ignored by default. The pages about [containers](Containers-and-Stacks.md), [networks](Networks.md), [clusters](Cluster.md), and the [desktop app](Desktop-App.md) say how to run theirs.

## Tests with real virtual machines

Tests that boot real VMs are ignored by default:

```bash
cargo build --release --target x86_64-unknown-linux-musl -p whiter-guest-agent
export WHITER_TEST_IMAGE=/path/to/cirros-x86_64-disk.img
export WHITER_TEST_AGENT=$PWD/target/x86_64-unknown-linux-musl/release/whiter-guest-agent
cargo test -p whiter-kvm -p whiter-daemon -- --ignored
```

## Releases

The scripts in [`scripts`](https://github.com/serhatzahman/WhiteR-VE/tree/master/scripts) build the packages: `package-server.sh` the server, `build-whiter-iso.sh` the installer image, and `package-desktop-windows.ps1`, `package-desktop-linux.sh`, and `package-android.ps1` the apps, and `package-cli.ps1` and `package-cli.sh` the command line program for the computers of people.

Hosts update themselves only with packages that carry the signature of the release key. [`sign-release.sh`](https://github.com/serhatzahman/WhiteR-VE/blob/master/scripts/sign-release.sh) writes it, and `RELEASE_KEY` in [`update.rs`](https://github.com/serhatzahman/WhiteR-VE/blob/master/crates/whiter-api/src/update.rs) is the public part. Whoever publishes their own builds needs their own key there. Android also accepts an update only if it is signed with the same key as before. Keep both keys safe and outside of the repository.

## This wiki

The pages are in [`docs/wiki`](https://github.com/serhatzahman/WhiteR-VE/tree/master/docs/wiki). Change them there. [`scripts/publish-wiki.sh`](https://github.com/serhatzahman/WhiteR-VE/blob/master/scripts/publish-wiki.sh) copies them to the wiki of GitHub.
