# WhiteR VE — Phase 1 Starter Prompt (Antigravity Neon + Opus 5.6)

Copy and paste the prompt below directly into Antigravity Neon with Opus 5.6:

```text
Follow .agent/rules/whiter-rules.md and .agent/workflows/01-architecture.md strictly (zero Web UI/WebView, zero Go, zero emojis, zero .unwrap()/.expect() in production crates, Apache-2.0).

We are starting Phase 1 (Server Core First on Ubuntu 24.04 LTS):
1. Implement the `StateStore` trait from `whiter-core` using pure-Rust embedded `redb` (ACID transactions, zero panics) for workloads, nodes, project quotas (`project_id`), encrypted Secrets Vault entries (`SecretEntry` with Argon2id + AES-256-GCM), and `AlertRule` definitions.
2. Wire `whiter-api` and `whiter-daemon` (`whiterd`) with:
   - Argon2id + JWT authentication and RBAC/project quota enforcement
   - REST endpoints: `/api/v1/health`, `GET/POST/DELETE /api/v1/workloads`, `GET /api/v1/nodes`, `GET/POST /api/v1/vault`, `GET/POST /api/v1/alerts`, and Prometheus `/metrics`
   - Live WebSocket telemetry stream (`/api/v1/ws`)
   - Ed25519-signed immutable `whiter-audit` logging hook on every mutating call
3. Keep all hypervisor calls cleanly behind `HypervisorBackend` in `whiter-core` so Linux KVM/QEMU starts in Phase 2 and a future pure-Rust kernel/VMM can plug in without changing upper layers.
4. Pass all verification gates before finishing:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
```
