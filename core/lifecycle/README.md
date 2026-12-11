# core/lifecycle

Daemon lifecycle orchestration shared by every Vapor surface
(macOS app, `vapor` CLI, future Windows / Linux apps).

Owns the cross-platform crash-loop guard, the autolaunch setting store,
and the `DaemonLifecycleManager` that ties them together over a
[`vapor_platform::ServiceInstaller`](../platform/src/service/mod.rs).

Authoritative reference: `docs/plans/core.md §2.3`.
Tasks: `docs/tasks/core.md`.

## What lives here

- `CrashLoopGuard`: pure-logic backoff policy. `baseDelay=2s`,
  `maxDelay=120s`, `maxConsecutiveFailuresBeforePause=5`,
  `failureWindow=600s` by default. It is the only implementation:
  the app has none of its own.
- `AutoLaunchSettingStore`: trait + JSON-file impl that reads / writes
  the `autoLaunch` key in `vapor.json`. Atomic-on-disk via
  temp-file-then-rename so the Swift `VaporConfigurationStore` and the
  Rust CLI can share one file.
- `DaemonLifecycleManager`: orchestrator (`bootstrap_if_needed`,
  `register_for_auto_launch`, `unregister_for_auto_launch`,
  `record_auto_launch`, `forget_unregistered_daemon`,
  `register_unexpected_daemon_exit`, `start_daemon_if_allowed`,
  `stop_daemon_for_termination`, `replace_daemon`,
  `acknowledge_crash_loop_pause`). The service half and the key are
  separate calls: the CLI writes the key once the service agrees, and
  a removal forgets the pause and the stop of the daemon after the key.
  A restart is `replace_daemon`, never a stop and a start: a stop says
  that the daemon is not meant to run. A start that the guard holds
  says that it is, so a later check does that start.
- `OwnedInstaller`: a `ServiceInstaller` bound to the runtime directory
  of one install. A job of another install, or one whose install cannot
  be proven, refuses every write and runs no command of the service
  manager.

## Why this crate exists

Three surfaces (the macOS app today; the `vapor` CLI; the Windows and
Linux apps if they ship) need identical autolaunch and crash-loop
behavior. Keeping that logic in Rust and consuming it from Swift through
the `vapor` CLI subprocess keeps the contract single-sourced: the app
never reimplements a lifecycle decision.

## Status

`vapor service install | uninstall | bootstrap | start | stop | restart |
status | check | acknowledge`, `vapor config set autoLaunch`, and `vapor
init` all drive `DaemonLifecycleManager`, and the macOS app calls the
`service` commands with `--json`. Durable crash-loop state lives at
`<vapor_dir>/state/lifecycle.json`.
