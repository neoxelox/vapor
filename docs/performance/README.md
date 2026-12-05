# Performance

Measurable performance and reliability targets, plus the harness that
validates them. Use this directory when you want to understand Vapor's
explicit SLOs, how they are enforced, or how to reproduce a performance
scenario locally.

## How to use this group

- **Shipping a feature?** Check the relevant SLO in
  `acceptance-budgets-and-benchmark-harness.md` and run
  `./scripts/perf.sh` before merging if the change is performance-
  sensitive.
- **Investigating a regression?** A red gate names the case, its
  figure, and its budget. `./scripts/perf.sh --only <group>` runs that
  group of the latency suite again; the soak cell is the reproducible
  starting point for CPU and memory. Each threshold says whether the
  gate checks it, a test asserts it in a constructed case, or nothing
  measures it yet.
- **A latency figure moved on purpose?** Measure its budget again on
  the runner. The steps are in the budgets document; a budget is never
  edited by hand.
- **Tuning the throttle or budget system?** SLOs constrain what you can
  change: user resource ceilings must hold under every scenario, and
  idle-boost must never preempt `Suspended`.
- **Enforcing in CI?** `docs/ci/README.md` covers how `perf.yml` is
  invoked and which thresholds gate a release.

## Documents

- `acceptance-budgets-and-benchmark-harness.md`: five-scenario SLO
  matrix (idle impact, load protection, storm backpressure, network
  degradation, crash durability) with explicit CPU / memory / disk /
  latency thresholds and the state of each one (gated, tested, not
  measured); the Tier 2 release gate and where it runs; the latency
  suite, which measures what a user waits for; the budgets of each
  class of host, the runs they came from, the rule that makes them,
  and how to measure them again; cross-product coverage requirements
  when layered with user resource ceilings and idle boost.

The budgets themselves are data next to the tool that reads them:
`tools/soak/src/perf/budgets.json`.

## Related references

- `docs/ci/overview.md`, where `perf.yml` is invoked and how it gates
  releases.
- `docs/ci/required-checks.md`: required status checks; `perf` is a
  release-only gate, not a PR-required check.
- `docs/tasks/core.md`: the runtime tasks that land (and tighten) these
  SLOs.

This area tracks measurable targets and repeatable validation methods;
SLO thresholds are expected to tighten as benchmark coverage matures.
Per-OS absolute numbers may differ on Windows/Linux once those platforms
ship; *ratios* (idle vs active, storm cap) must stay consistent.
