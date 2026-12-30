# Distribution Trust Chain: macOS

Cross-platform distribution policy lives in
`docs/operations/distribution-trust-chain.md` (which delegates to this file
and its sibling per-platform docs). This document covers only the macOS
artifacts.

## Scope

Define release trust requirements for the macOS installer and the app,
the daemon, and the CLI that it holds.

## Required controls

- Code signing for the app bundle and every bundled executable
  (app, daemon, CLI), with the Developer ID Application certificate.
- Code signing for the installer, with the Developer ID Installer
  certificate.
- Hardened runtime enabled for distributable binaries.
- Notarization for the app and for the installer.
- No entitlement on any executable (see "Entitlements").

## Release pipeline policy

1. Build signed artifacts for app (`Vapor`), daemon (`vapord`), and
   CLI (`vapor`).
2. Validate the signatures, then the entitlements. `package.sh` does
   both before Apple or the installer gets the app.
3. Submit for notarization and read Apple's answer. `notarytool submit
   --wait` exits 0 for a refused submission, so `package.sh` reads the
   status, and on anything but `Accepted` it prints the notarization
   log and fails.
4. Staple the ticket, then check the stapled app: `stapler validate`,
   and `spctl -a -t exec`, the question Gatekeeper asks at first
   launch. Either failure fails the package.
5. Build the installer from the stapled app, sign it, and take it
   through the same notarization and stapling. Check it with `stapler
   validate` and `spctl -a -t install`, the question Gatekeeper asks
   when the user opens it.
6. Publish only notarization-passing artifacts.

The app and the installer are signed together or not at all:
`package.sh` refuses one identity without the other. With neither, both
are unsigned, which is what a prerelease ships. The signed path has not
run yet: no signing material exists (`docs/tasks/macos.md`).

The app is built for Apple silicon. There is no Intel Mac build.

## Entitlements

An entitlement lets a process do what macOS refuses it by default.
Vapor needs none, so the app, `vapord`, and the CLI are signed with
none.

`apps/macos/scripts/verify-entitlements.sh` reads the signature of
every executable in the bundle. `package.sh` runs it in every package
build: the unsigned one of a pull request, the one of a release, and a
local one. The build fails when an executable has an entitlement, and
when its signature cannot be read. No variable and no setting outside
the repository can add one. A change that needs an entitlement passes
the file to `codesign` in `package.sh` and changes the rule in the
check, so its review sees both.

Tier 1 runs the check on ad hoc signatures, with the hardened runtime
and without it (`scripts/tests/package.sh`). It has not read a
Developer ID signature yet, because no signing material exists.

## Rollback

A user goes back to an earlier version by the install of its older
installer over the app. The policy, and the check that each published
release still holds that file, are in `../release-process.md`
("Rollback and corrective release policy").

The macOS part is the installer. With a version check on the app
bundle, Installer does not replace a newer app with an older one.
`package.sh` turns the version check off, and
`apps/macos/scripts/verify-package.sh` fails when an installer has it
(in `PackageInfo`). With `--install` the script also goes back for
real: it installs a copy of the app with a higher version, then the
installer under test, and checks that the app and the CLI are those of
the installer. The `build` and `release` workflows do this on their
runners with every installer they make. The app and the daemon do not
run there, so it proves what is on the disk and not how a running
Vapor takes the change.

## Implementation requirements

- App packaging pipeline is script-first (`apps/macos/scripts/package.sh`)
  and CI-runnable.
- No release binary holds the path of the checkout that built it: the
  repository is public, and a path names the machine and its user.
  `package.sh` strips the debug map of the app executable, which names
  each object file by its full path, and refuses a binary that still
  holds the path. A path of the checkout is compiled into debug builds
  only.
- Pipeline must produce `dist/Vapor.app` and the installer
  `dist/Vapor-macos-arm64.pkg` without requiring Xcode archive UI
  flows. The installer is the release asset.
- The installer puts `Vapor.app` in `/Applications`. Its bundle is not
  relocatable, so Installer never moves the install to another copy of
  the app that the Mac holds, and it carries no version check, so the
  package a user opens is the version the user gets. Its distribution
  refuses an Intel Mac and a macOS below the minimum.
- The installer's `postinstall` script links `/usr/local/bin/vapor` to
  `Contents/Helpers/vapor` in the installed app, so the CLI is on the
  `PATH` and an update of the app updates it. It replaces a link of an
  earlier install and a link that leads nowhere; another program with
  that name stays, and the install still succeeds. The script runs as
  root: keep it to the link, and test a change with
  `scripts/tests/installer.sh`. The one other piece of the release that
  runs as root is the helper of `vapor uninstall` (see "Removal").
- `dist/Vapor.app` must include four executables:
  - `Contents/MacOS/Vapor`
  - `Contents/MacOS/vapord`
  - `Contents/Helpers/vapor` (the CLI; kept out of `Contents/MacOS/`
    because the default macOS filesystem is case-insensitive and
    `vapor` would collide with `Vapor`)
  - `Contents/Helpers/vapors` (the supervisor, which the CLI becomes when
    launchd starts it)
- Runtime daemon launch path must be the bundled binary
  (`Contents/MacOS/vapord`) only; the bundled CLI resolves it first as
  a sibling, then at `../MacOS/vapord`. Started through the link on the
  `PATH`, the CLI follows the link first, so it finds the daemon in the
  app and a service definition pins the binary, not the link.
- Xcode project/workspace support remains optional debugging convenience
  only.

## Removal

The app, the link, and the record of the package belong to root, so
`vapor uninstall` needs an administrator for those three. One short
shell text removes them. It runs as `/usr/bin/env -i /bin/bash -p -c`,
two fixed system binaries, with no variable of the caller. It names
`bash` because `/bin/sh` of a Mac can be set to another shell. Every path
in it is a constant of Vapor: nothing from the user, from `vapor.json`,
or from the bundle gets into it.

The helper asks for the rights first, checks that it runs as root, and
then waits for one word on its input. At the end of that input, or at
another word, it removes nothing. So a closed password question, or a
command that dies, leaves the install whole. A command that stops
before the word closes that input and waits a few seconds at most for
the helper to end. A `sudo` helper that it cannot kill then stays, with
no input, and removes nothing. After the word it checks
by itself that the link leads to the CLI of Vapor. A part that cannot
be removed keeps none of the others, and the message of the command
names each part that stays, with the words of the program that failed.

A terminal asks through `sudo`. A caller with no terminal passes
`--dialog`, and macOS asks in a dialog of Authorization Services. The
command starts the helper with `AuthorizationExecuteWithPrivileges`,
which Apple deprecated in macOS 10.7 and still ships in macOS 27. That
function makes root the effective user only: the real user stays the one
of the account. A shell gives these rights up when it starts, unless it
has the option `-p`. If a shell gives them up all the same, the check
for root ends the helper, and nothing changes.

The other ways to a dialog are worse:

- Its successors (`SMJobBless`, `SMAppService`) install a helper that
  stays on the Mac, for an app that does this one time and is gone.
- `osascript` with administrator privileges needs no deprecated
  function, but its dialog names a shell and says that Apple could not
  check it for malware.

The function is looked up at the time of use and not linked. On a macOS
that removed it, `vapor` starts as before and only `--dialog` fails:
the command changes nothing, ends with the code
`administrator-dialog-failed`, and names `vapor uninstall` in a
terminal. The dialog of an unsigned build has a line that Apple could
not verify `vapor`. That a notarized build has none is not checked yet:
no signing material exists (`docs/tasks/macos.md`). Not checked either:
whether macOS lets root remove a notarized app from a terminal that has
no permission for App Management. When it does not, the command names
the app as the part that stays, with the reason.

## Secrets management

Signing identities, notarization profile, and keychain access live in the
GitHub Environment `release-macos` (not repository-wide secrets), next
to the Google Drive OAuth client (`VAPOR_GDRIVE_CLIENT_ID`,
`VAPOR_GDRIVE_CLIENT_SECRET`) that the package job compiles into
`vapor` and `vapord`. See `AGENTS.md §7` for the general policy and
`../provider-auth-operations.md` for the client.

## Validation checklist

- App, daemon, and installer signatures are valid on clean host.
- An install on a clean host leaves the app in `/Applications` and
  `vapor` on the `PATH` (`apps/macos/scripts/verify-package.sh
  --install`, which the `build` and `release` workflows run on their
  runners).
- The installer holds the licence notices of the work of other
  projects in the app, `Contents/Resources/Acknowledgments.txt`: the
  Phosphor icons, and each Rust crate that `vapor` and
  `vapord` link
  (`apps/macos/scripts/verify-package.sh`). The package build writes
  the crate notices from the sources that it fetched, with no network,
  and stops for a crate with no licence text (`tools/notices`).
- Next to it, `Contents/Resources/Acknowledgments-RustStandardLibrary.html`
  holds the notices of the Rust standard library, which both binaries
  hold. It is the file of the Rust project that the `rustc` component
  of the toolchain ships, copied byte for byte; the package build stops
  when the toolchain has none.
- LaunchAgent/login item behavior is stable across install/upgrade.
- No executable has an entitlement
  (`apps/macos/scripts/verify-entitlements.sh`, in every package
  build).
- The installer replaces a newer app
  (`apps/macos/scripts/verify-package.sh --install`, on a runner), and
  each published release still holds its installer
  (`scripts/rollback.sh`, in release preflight).

## Ownership and updates

- Owner: release engineering (project owner until a dedicated owner
  exists).
- Update cadence: each release cycle and any signing/notarization incident.
