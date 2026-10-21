# hft-hunter Agent Instructions

## Non-negotiables

- Surgical edits only: every changed line must trace to the request. No drive-by refactors, no reformatting untouched code, no deleting pre-existing dead code (mention it instead).
- Fix root causes. Never silence a warning, weaken a check, or patch a symptom to make a gate pass.
- Never report completion while any `just` gate below fails. Report the failure verbatim and stop.
- Stop and ask when a request is ambiguous, conflicts with existing conventions, or requires credentials, publishing, or destructive operations.
- When a correction reveals a missing rule, add one specific rule here ("always X for Y", never "be careful with Y"); delete rules that never catch real errors.

## Scope

- Three programs with different hosts: `bin/hunter` (control-plane CLI on the operator machine), `bin/hunter-agent` (probe daemon installed on each candidate EC2 instance), and the collector (`hunter serve-collector`, also embeddable in `hunter hunt`).
- `crates/` holds the engine: `common` (domain types), `probe` (TCP/TLS/HTTP/WS/ICMP/UDP probing), `stats` (HDR-histogram latency), `collect` (Axum collector + JSONL storage), `report` (p99 ranking and rendering), `cloud` (EC2 fleet orchestration), `mockex` (mock exchange server).
- `bin/mock-exchange` is a local testing helper only; it plays no role in a real AWS hunt.
- `deploy/terraform/` is the one-time VPC/subnet/security-group baseline; per-instance lifecycle belongs to the `hunter` CLI, not to Terraform.
- English only in code, comments, docs, and commit messages.

## Execution

- Parallelize aggressively: dispatch subagents for independent research, exploration, and implementation.
- NEVER run two `cargo` commands concurrently, and never overlap file edits with a running `cargo` command (`target/` file lock): finish edits, wait, then run.
- NEVER use `git worktree`. Edit the current branch in place.
- TDD for behavior changes: failing test first, smallest change to pass, then run `just test-all`.

## Verification loop

After each feature or bug fix, in order; any failure means the task is not done:

```bash
just format
just lint
just test
just test-all
```

Never point a probe or a fleet run at a real exchange or a real AWS account from an automated check: use `mock-exchange` and `dry_run = true`.

## Workspace rules

- Never hand-type dependency versions. Add per-crate deps with `cargo add <crate> -p <crate>`. Shared deps go into root `[workspace.dependencies]` — numeric versions only, no features — and are referenced with `dep = { workspace = true }`.
- Sub-crates inherit `version`/`edition`/`license`/`repository` via `workspace = true`.
- There is no `rust-toolchain.toml`; CI installs nightly. Use `cargo +nightly fmt` / `cargo +nightly clippy` as the Justfile does.
- `.cargo/config.toml` sets `rustc-wrapper = "kache"`. Unset the wrapper when invoking clippy manually (`RUSTC_WRAPPER=`), exactly as the Justfile does; CI also clears `CARGO_BUILD_RUSTC_WRAPPER`.
- Workspace lints deny `unwrap_used`, `expect_used`, `panic`, `allow_attributes`, `todo`, `unimplemented`, `dbg_macro`, `print_stdout`, and `print_stderr`. The only escape hatch is `#[expect(lint, reason = "...")]`; the CLI uses it for its stdout output.
- `cargo shear` is the unused-dependency gate: a dependency that no member actually uses must not stay in that member's manifest.
- `proptest` lives in `crates/common` and `crates/stats` and stays inside the ordinary `cargo test` loop.

## Dependency choices

- No HTTP client library is used: HTTP is measured over raw TCP/TLS in `crates/probe`, and the collector is an `axum` server.
- WebSocket: `tokio-tungstenite` with rustls and `webpki-roots`; TLS for probes uses `tokio-rustls`.
- ICMP: `surge-ping`; DNS resolution: `dns-lookup`.
- Latency statistics: `hdrhistogram` (never hand-rolled percentiles).
- AWS: `aws-config` plus `aws-sdk-ec2`; never call the EC2 API by hand.
- Errors: `thiserror` in `crates/`, `eyre` in `bin/`. Concrete error types through `?`; no string errors.
- Logging: `tracing` with `tracing-subscriber`'s `env-filter`. Never `log`.
- Forbidden by default: `anyhow`, `log`, `reqwest`, `dashmap`.

## Code conventions

- Config is TOML read through the `config` crate: `config/hunter.toml` is the main file, `config/targets/*.toml` are reusable target sets. Every new knob needs a default that keeps the sample config working.
- Probe kinds are a closed set in `crates/common`: `tcp_connect`, `tls_handshake`, `http`, `ws_ping`, `ws_order_create`, `ws_order_cancel`, `icmp`, `udp_rtt`. Add a new kind there plus a matching probe implementation in `crates/probe`.
- Ranking is by p99 latency; keep the ranking key and the report rendering in `crates/report` in sync.
- `crates/collect` stores results as JSONL on disk; the on-disk format is the contract between the collector, the agent, and `hunter report`.
- The agent binary is built for the EC2 target architecture: on a non-Linux host cross-compile with `--target x86_64-unknown-linux-gnu`.
