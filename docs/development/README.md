# Development

Everything a contributor (human or AI) needs to bootstrap, build, test,
and validate Vapor locally. Use this directory for local script entry
points, toolchain expectations, and conventions that apply across the
workspace.

## How to use this group

- **New contributor?** Start with `runbook.md`; it lists every
  `./scripts/*` entry point and when to use it. Cross-reference
  `toolchain-baseline.md` to confirm your local toolchain matches the
  known-good set.
- **Upgrading a toolchain?** Policy is "latest stable by default" per
  `AGENTS.md §8.2`; `toolchain-baseline.md` is informational and should
  be updated when the contributor baseline shifts materially.
- **Running the same checks as CI?** `docs/ci/README.md` maps every
  workflow to the same `./scripts/*` entry points listed in the
  runbook, so local and CI validation stay identical.
- **Shipping a feature or fix that changes runtime behavior?** Run its
  scenarios with `./scripts/e2e.sh --only Sxx`, and read
  `e2e-verification.md` for when the tier is required and how to
  extend it.
- **Changing the Mac app or its install?** Run `./scripts/vm.sh` and
  read `vm-verification.md`: it tests the installed app in a macOS
  virtual machine and keeps screenshots of what it saw.

## Documents

- `runbook.md`: repository bootstrap (workspace layout, binary names,
  crates and tools), local script entry points for build / test / lint /
  format / perf, stack-specific helpers (Rust and Swift), runtime-path
  defaults (`VAPOR_DIR=./.vapor` for dev/test), and release-build
  policy knobs (Rust release profile, Swift optimization flags).
- `toolchain-baseline.md`: known-good local reference toolchain (macOS
  version, Rust/Cargo, Swift driver, Swift compiler). Pre-GA this is a
  reference, not a hard pin; the project targets latest stable by
  default.
- `soak-testing.md`: the Tier S process: the real binaries under
  hours of seeded file churn on both sides, fault injection, the model
  and its oracle, the status and report files an agent reads, how to
  triage the first violation, and where the long runs happen
  (`./scripts/soak.sh`).
- `e2e-verification.md`: the Tier E2E process: black-box verification
  of the real `vapor`/`vapord` binaries by the `tools/e2e` harness,
  one disposable `.vapor/e2e/` sandbox per scenario
  (`./scripts/e2e.sh`). Covers the safety contract, the shared tree
  oracle and log-hygiene checks, verdicts and known gaps, when a
  change requires an E2E run, the scenario catalog, and the discipline
  rules for adding scenarios.
- `vm-verification.md`: the Tier VM process: the packaged installer
  installed in a macOS virtual machine made with Tart, and the app
  driven as a user does by the `tools/vm` harness (`./scripts/vm.sh`).
  Covers the safety contract, what a contributor installs one time,
  when a change requires a run, the evidence a run keeps, the guests,
  the manual guest, the scenario catalog, and how to add a scenario.

## Related references

- `docs/ci/README.md`: how those same scripts run in CI.
- `docs/architecture/testing-strategy.md`: the authoritative reference
  for the test taxonomy, discipline rules, per-surface scope, and the
  explicit "do not test" list. Read before writing or reviewing a test.
- `docs/plans/core.md`: the runtime plan behind the workspace structure
  the runbook covers (`core/platform`, `core/lifecycle`, `core/cli`).
