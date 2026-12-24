# core/platform

Trait catalog and per-OS native implementations for the Vapor runtime's
platform-sensitive seams. The engine code in `core/daemon`,
`core/providers`, `core/lifecycle`, and `core/cli` consumes these traits
instead of reaching for OS APIs directly.

Authoritative reference: `docs/architecture/platform-abstractions.md`.
Governing plan: `docs/plans/core.md` §3.
Tasks: `docs/tasks/core.md`.

## Module layout

- `fs_watch`: recursive filesystem watcher (FSEvents on macOS;
  ReadDirectoryChangesW on Windows; inotify / fanotify on Linux).
- `service`: install / start / stop the daemon as a platform-native
  background service (LaunchAgent on macOS; Task Scheduler / SCM on
  Windows; systemd on Linux).
- `secrets`, per-provider OAuth tokens and other credentials. Keychain
  Services on macOS (shipped); on Linux the Secret Service of the
  desktop session; on both, the external program that
  `VAPOR_SECRETS_COMMAND` names, when it names one. Never a plain
  file. Credential Manager on Windows (a stub).
- `metrics`: `PlatformMetricsSampler` returning fresh `ThrottleInputs`
  once per throttle interval (host CPU, power, thermal, memory and user
  presence on macOS; `/proc` and `/sys` on Linux; static defaults on
  Windows).
- `idle`: user-idle duration source (HID idle clock on macOS; on Linux
  a host with no graphical session counts as idle and one with a
  session reads zero, so idle boost stays off there; zero on Windows).
- `trash`: the user's own trash (`TrashBin`: the Finder trash on
  macOS, the XDG trash on Linux), which the daemon's trash uses when
  `trash.useSystem` is on.
- `fs_caps`: filesystem capabilities (xattr / ADS support, case
  sensitivity).
- `mounts`: the folders that a volume is mounted at (`MountTable`:
  `getfsstat` on macOS, `/proc/self/mountinfo` on Linux, none on
  Windows), which says where a disk is with no folder read.
- `process`: graceful-shutdown signal handler registration.
- `allocator`: on Linux with glibc, two arenas for all threads of the
  daemon. It is a function and no trait: the other hosts have nothing to
  set.

Each module exports the trait, an `InMemory*` test fake that compiles on
every OS, and a `Native*` per-OS implementation selected at compile time
via `#[cfg(target_os = "...")]`. The macOS implementations are the ones
the runtime ships with. Linux has native implementations and no app or
release lane yet. The Windows ones are stubs (`Unsupported` errors or
neutral defaults); that work is optional and listed in
`docs/tasks/README.md`.

## Why this crate exists

Three reasons, in order:

1. **One place for OS specifics.** Engine code stays portable; the
   `#[cfg]` machinery lives in this crate only.
2. **Test injectability.** Every trait has an in-memory fake so unit
   tests run on any host without touching OS APIs.
3. **Native-optimal implementations.** When a portable wrapper crate
   leaves performance on the table, the per-OS module replaces it with a
   direct native call behind the same trait, no engine changes needed.

## Adding a new trait

1. Create `src/<trait>.rs` with the trait definition + in-memory fake.
2. Optionally split the per-OS native impl into `src/<trait>/<os>.rs`
   when the implementation is non-trivial (see `service/macos.rs`).
3. Re-export the public surface from `src/lib.rs`.
4. Update `docs/architecture/platform-abstractions.md` with the new
   trait, its contract, and the per-OS native APIs.
5. Write one contract test body in the module and run it against the
   fake and every native impl (see `secrets/mod.rs`), so fake-vs-native
   drift fails the suite.

## Adding a new OS

Open `docs/architecture/platform-abstractions.md` §"Adding a new
platform" and follow the checklist: every trait module needs an
`<os>.rs` sibling, the parity tests must pass, and the Cargo CI matrix
needs the new target triple.
