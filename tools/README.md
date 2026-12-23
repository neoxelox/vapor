# tools

Development tools that live in the Cargo workspace so `format`, `lint`,
and `test` cover them, but never ship in a release artifact.

- `e2e/`: `vapor-e2e`, the Tier E2E harness: drives the real `vapor`
  and `vapord` binaries black-box inside disposable sandboxes under
  `.vapor/e2e/`. Entry point `./scripts/e2e.sh`; process doc
  `docs/development/e2e-verification.md`; procedure the `vapor-e2e`
  skill.

- `vm/`: `vapor-vm`, the Tier VM harness: installs the packaged app
  in a macOS virtual machine made with Tart and acts on it as a user
  does, with screenshots of each scenario under `.vapor/vm/`. `vm/driver/` is the Swift tool that reads and clicks
  the controls of the app inside the guest. Reuses the harness
  library. Entry point `./scripts/vm.sh`; process doc
  `docs/development/vm-verification.md`; procedure the `vapor-vm`
  skill.

- `virtual-mac/`: `vapor-virtual-mac`, the one rule that tells a
  virtual Mac from the Mac of a person. The harnesses and the tests that
  attach a disk image, install a launchd job, or remove the installed
  app ask it, and refuse outside a virtual machine.

- `fuzz/`: `vapor-fuzz`, one fuzz target for each parser that reads
  input Vapor did not write, the corpus of each under `fuzz/corpus/`,
  the Tier 1 replay of that corpus, and the bounded run on stable.
  `fuzz/libfuzzer/` drives the same targets under `cargo-fuzz`; it is
  outside the workspace because it needs a nightly toolchain. Entry
  point `./scripts/fuzz.sh`; process doc
  `docs/architecture/testing-strategy.md` (Fuzz tests).

- `notices/`: `vapor-notices`, which writes the licence notices of the
  Rust crates that a program links, from the licence files of their
  sources, with no network. It reads `cargo tree`, which needs only the
  crates that the build of that program fetched. In an `OR` it takes
  the first licence of its order (MIT first), and keeps the copyright
  lines that only the licence files that it leaves out hold. Each
  licence file in a folder of a crate goes in too: it covers code that
  the crate took from another project. It stops for a crate with
  no licence text, a licence text that is not what the crate says, and
  a licence that `deny.toml` does not accept; a test keeps its list and
  the list of `deny.toml` the same. `apps/macos/scripts/package.sh`
  runs it for `Contents/Resources/Acknowledgments.txt`, and its Tier 1
  test runs it for the host on every pull request, so a new crate with
  no licence text fails there.

- `soak/`: `vapor-soak`, the Tier S driver: hours of seeded file
  churn on both sides of a real daemon, fault injection, and a
  model-checked no-loss oracle after every phase. Reuses the harness
  library. Entry point `./scripts/soak.sh`; process doc
  `docs/development/soak-testing.md`; procedure the `vapor-soak` skill.
