# Contributing to gpuviewer

Thanks for helping. gpuviewer is a solo-maintained project with one rule above all others:
**every number it shows must be true, and every absence must say why.** Read
[`docs/honesty.md`](docs/honesty.md) before changing what the UI or the stream says.

## Build and test (no GPU needed)

```sh
cargo build --workspace
cargo test --workspace                                   # every test runs on the mock backend
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings   # what CI gates on
cargo +1.95.0 check --workspace --all-targets --locked   # the MSRV (CI checks it too)
```

Run the apps on simulated GPUs:

```sh
cargo run -- --mock                     # TUI
cargo run -p gpuviewer-gui -- --mock    # desktop window
cargo run -- demo                       # 8h of seeded history, opened scrolled back
GPV_MOCK_SCENARIO=idle cargo run -- --mock --json --interval 100   # a parked machine:
                                        # no load, no processes — exercises the idle backoff
```

`GPV_MOCK_SCENARIO` selects the simulation: unset = the default busy story (throttling,
VRAM pressure, process churn); `idle` = every GPU parked, for idle-cost measurements
(`tools/bench-idle.sh`) and backoff tests.

## House rules

- **`None` is never `0`.** A metric a source cannot read is `None` end to end and renders
  "—" with a reason (`gpuviewer_core::absence`). Never default it to zero.
- **Facts vs inferences.** Driver facts are stated plainly; anything inferred is labeled
  "likely" and carries its evidence.
- **Truncation says so** ("+N more"); **unrecorded time is a hole**, never a line to zero;
  stale/lost data is tagged.
- **Tests come with the change.** Backends are tested against fixture trees under
  `crates/core/tests/fixtures/` (decoy values included); the NDJSON contract suite and the
  JSON Schema must change together with `docs/spec/ndjson-v1.md`; CLI behavior is pinned in
  `crates/tui/tests/launch_artifacts.rs`.
- **Never hard-link a vendor SDK** (NVML is `dlopen`ed; AMD/Intel are sysfs).
- **Every `unsafe` block has a `// SAFETY:` comment** (clippy enforces it).
- Schema changes bump `SCHEMA_VERSION` and add a migration; never add constraints that can
  fail on existing data.

`CLAUDE.md` is the full architecture record (it is written for AI assistants but is the most
complete map of the code); `docs/research/04-synthesis.md` explains the product decisions.

## Reports that help most

- **Hardware reports** — run `gpuviewer doctor` (or `doctor --json`) on a real GPU and file
  the *Hardware report* issue. CI has no GPUs, so these are how AMD, Intel Arc, Windows and
  Apple Silicon support moves from "unverified" to "verified".
- **Bugs** — the *Bug report* template asks for the version, `doctor` output and steps.

Security issues go through private advisories — see [`SECURITY.md`](SECURITY.md).

## Licensing

Contributions are dual-licensed MIT OR Apache-2.0, like the project.
