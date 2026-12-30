# Provider Auth Operations

## Scope

Operational policy for cloud-provider authentication and token
lifecycle. Google Drive is the first real provider; the policies here
are provider-neutral unless a section says otherwise.

## OAuth flow baseline (Google Drive)

- OAuth 2.0 with PKCE (`S256` code challenge, RFC 7636).
  `vapor auth login` runs the whole flow: it starts a
  loopback listener on `127.0.0.1`, opens the consent page in the
  default browser, receives the redirect, exchanges the code, and
  stores the sign-in. The browser gets its page last: "You’re signed
  in", or "That didn’t work" with the word that Vapor shows the reason. A
  page (`core/cli/src/commands/sign_in_page.rs`) loads nothing, runs no
  script, and names no account. `vapor init` does the same. The command
  waits up to 30 minutes for the consent. The consent page stays open
  in the browser after that and looks alive, so a wait that timed out
  leaves a small process on the redirect address for one day (`vapor
  auth expired`, hidden): a sign-in that comes late gets a page that
  says "That took too long", where the browser showed a refused connection
  before. The process holds no secret and answers every request with
  that one page. The command runs the browser flow only from a
  terminal; `--browser` runs it without one (the app's Sign In
  button). A token made elsewhere goes in on stdin (`<command
  that prints the token> | vapor auth login --token -`); a token given
  as an argument is refused and not stored, because an argument shows
  in the process list and stays in the shell history.
- An onboarding signs in before the profile exists, so its folder step
  can look into the account: `vapor init` does, and `vapor auth login
  --provider gdrive` is the same step for an app. The token is stored
  under the id that the first profile gets (`main`) and the
  provider. It stays when the user stops before the folders: the next
  run goes on at the folders, `vapor auth status` lists it as waiting
  for its profile, and `vapor auth logout` removes it. When `vapor init`
  or `vapor profiles add` then writes the profile for another provider,
  the sign-in of the first one is removed. The look of `vapor init`
  into the account runs in `vapord cloud`, which reads the stored
  sign-in: on a build with no Developer ID the keychain gives the
  stored item to `vapord` only ("A look into the account" below).
- A profile that exists changes its provider with two commands, and a
  terminal needs no app for it:

  1. `vapor auth login --profile <id> --provider <provider>` signs in to
     the new provider. The sign-in waits, and the profile syncs on with
     the provider that it has. A provider with no sign-in needs no such
     step.
  2. `vapor profiles set <id> --provider <provider> --cloud <folder>`
     changes the provider and the cloud folder, and removes the sign-in
     to the provider before. A running daemon follows within seconds.

  `vapor auth status` lists a sign-in that waits for the change under
  `switching`, `vapor auth account --provider` and `vapor folders list
  --provider` answer for it, and `vapor auth logout --profile <id>
  --provider <provider>` removes it alone. With no `--provider`, a
  sign-out removes every sign-in of the profile. The first command needs
  `--profile`: with no id, the sign-in could be for a new profile. The
  second one is refused with `sign-in-required` and writes nothing while
  the new provider needs a sign-in that is not there. What the daemon
  does with the new cloud folder is in `docs/architecture/data-flow.md`
  §Root identity.
- No backend takes part. PKCE and the loopback redirect protect the
  code exchange, and the app talks to Google directly.
- Requested scope is `https://www.googleapis.com/auth/drive` (full
  Drive): Vapor syncs a user-chosen folder that other tools may also
  write, which the per-app `drive.file` scope cannot see.
- Tokens are stored only in the platform `SecretStore`
  (`core/platform/secrets`; Keychain on macOS) under the
  profile-namespaced key `auth.{profile_id}.{provider}.token`, as a
  JSON document `{accessToken, refreshToken, expiresAtMs}`.

## The OAuth client

- One OAuth client of type "Desktop app" serves every install. Its id
  and secret are compiled into `vapor` and `vapord` from the build
  environment's `VAPOR_GDRIVE_CLIENT_ID` and
  `VAPOR_GDRIVE_CLIENT_SECRET`
  (`core/providers/src/gdrive/oauth.rs`, `client_credentials`).
- The secret ships in the binary on purpose. Google documents that an
  installed app cannot keep a secret and does not treat it as one, yet
  its token endpoint still asks a Desktop client for it.
- The values never enter the repository. It is public, and Google's
  API terms ask a developer to stop other apps from reusing its
  credentials. Release builds read them from the `release-<platform>`
  environment secrets; a stable tag refuses to package without them
  and a prerelease ships without Drive sign-in and says so
  (`release-process.md`). Local builds read them from the gitignored
  `.env` through `scripts/dotenv.sh`, which `scripts/rust/build.sh`
  and `apps/macos/scripts/package.sh` source; plain `cargo build` sees
  only the shell's environment.
- The same variables at run time override the built-in client. The id
  and secret always come from one place: pairing an overriding id with
  the built-in secret would fail every token request with
  `invalid_client`.
- `vapor doctor` names the client a binary uses in its
  `gdrive-oauth-client` row: built in, from the environment, or none.
  It prints the id, which is public, and never the secret.
- The e2e harness and the soak build their binaries without a client
  and refuse a filesystem-provider run over binaries that carry one. A
  sandbox has a secret scope of its own (see below), so it cannot read
  the sign-in of the real install; the refusal is the second barrier,
  and it keeps a test binary from ever starting a real sign-in. In its
  Google Drive mode the harness gives each sandbox a store of its own
  through `VAPOR_SECRETS_COMMAND` (below), in the memory of the
  harness, so a sandbox uses no keychain
  (`docs/development/e2e-verification.md`).

## Consent screen status and token lifetime

Google's rules for the consent screen decide how long a sign-in lasts:

- **Testing.** Only test users added by hand (up to 100) can sign in,
  and Google expires every refresh token after 7 days. The profile
  then signs out once a week; the sign-in hold below keeps that to a
  click. The sign-in of the dedicated test account ends the same way,
  and `./scripts/e2e.sh --drive-sign-in` renews it in one step
  (`docs/development/e2e-verification.md`).
- **In production, unverified.** Refresh tokens stop expiring. Every
  user sees a "Google hasn't verified this app" screen once at
  consent, and the client is capped at 100 users.
- **In production, verified.** The full `drive` scope is a restricted
  scope: Google requires app verification (a verified domain, a
  homepage, a privacy policy, a demo video) and a yearly third-party
  security assessment before the client serves the public.

Vapor's client is in Testing, with the project owner as its one test
user, and no verification is asked from Google for now (owner,
2026-11-29). Vapor keeps the full `drive` scope, which the product
needs, so a sign-in with that client ends after 7 days. The
verification path is decided again before other people use Vapor, and
that decision gates general availability of the Drive provider
(`docs/tasks/core.md`).

## One scope for each runtime directory

A secret belongs to the runtime directory that stored it. The default
directory (`~/.vapor`) uses the plain name
(`auth.main.gdrive.token`). Any other directory (`VAPOR_DIR`, a dev
checkout's `./.vapor`, an e2e sandbox) puts `dir-<hash of the
directory>.` before the name, and its commands list, read, and remove
only names with that prefix. A sandbox therefore cannot use or remove
the sign-in of the real install, and a sign-in made in one directory
is not visible in another: sign in again there.

The directory counts with its links followed, so the service and a shell
find one sign-in also when the home folder is reached through a link.
`1.0.0-alpha.2` and older versions compared the path as it was spelled, and
the two had a name each. Every process has the name of the service now, and
looks under the plain name of the shell when that one holds nothing. A new
sign-in and a sign-out remove the other one. The plain names belong to the
runtime directory in the home of the account, from the user database. A
process whose runtime directory is in another `HOME` has a scope, and never
reads or removes what the real install stored. `1.0.0-alpha.2` gave it the
plain names when that directory was `~/.vapor` there, so such a process signs
in one more time. A runtime directory that is not
the default one had one name in both, except for a process that got its path
through a link and not from `VAPOR_DIR`: only such a process finds what it
stored.

## Where tokens live on macOS

- Each secret is one generic-password item in the user's login
  keychain. The service attribute is `sh.arn.vapor` and the account
  attribute is the secret name (`auth.main.gdrive.token` for the
  first profile), so Keychain Access lists every Vapor entry under
  one search term and a user can remove them by hand.
- The daemon binary creates the item. `vapor auth login` and the
  app's sign-in do not write to the keychain themselves: they run the
  `vapord` next to them (side by side in a build directory, or
  `Contents/MacOS/vapord` inside the bundle) as `vapord secret set
  <name>` with the value on standard input, never on the command
  line. macOS lets a process read an item with no dialog only when the
  item names that process twice: in its access list, and in a second
  list that the keychain fills from the code signature of the process
  that creates the item. An item that `vapor` creates is closed to
  `vapord` on a build with no Developer ID, whatever its access list
  says. So the binary that reads the token writes it. The access list
  still names both binaries: the daemon, and the CLI, which reads a
  sign-in only when no `vapord` is next to it ("A look into the
  account" below). It names no other program; the app binary reads no
  secret. `vapor run` is that binary too: it
  becomes the `vapord` next to it, so a daemon that is started by hand
  reads the sign-in as the daemon of the service does.
- The helper ends with exit status 0 when it wrote or removed the
  item, 3 when the store could not be asked (no login keychain, a
  locked one), and 1 for any other failure. Its standard error holds
  the reason, which `vapor auth` prints.
- A store over an item that exists removes the item and adds it again,
  because only the creation writes the two lists: a sign-in after an
  update gives the item the lists of the binaries that run now.
- No Vapor process opens a keychain dialog: not the daemon, not a
  sign-in. Each turns the keychain interaction off for its whole
  process before its first call, so a call that would need the user's
  consent fails at once, and its error says what to do. A dialog from
  the daemon would sit unseen and block the read. The interaction flag
  does not cover every case: a change of the attributes of an item by
  a binary that did not create it asks for the keychain password all
  the same. So the store never changes attributes; it removes and adds.
- Development builds and prerelease builds are not signed with a
  Developer ID, and macOS identifies such a binary by its content
  hash. After an update of such a build the daemon cannot read the
  stored sign-in, the profile asks for one sign-in, and that sign-in
  replaces the item with no dialog: macOS lets the binary at the path
  of the one that wrote the item remove it. This was measured in a Mac
  guest, both ways between two builds. An update of a build signed with
  a Developer ID was not measured.
- An item that an older build made keeps its old access list until
  the next sign-in.
- A copy of Vapor at another path (a second app bundle, a build
  directory) removes the item at its sign-in, with no dialog, and adds
  its own, which opens to that copy only. The daemon of the first copy
  then asks for one sign-in, and that sign-in replaces the item again.
  Any program of the same user can remove the stored sign-in this way,
  with no dialog, and the cost is one sign-in. It cannot read the
  sign-in: only the programs on the access list read it with no
  dialog, and Vapor's own daemon at another path gets a refusal.
- An item with the name of a sign-in that another program made, with
  an owner of its own: macOS lets only that owner remove it. The
  sign-in then fails, keeps the item, and says "macOS does not let
  Vapor replace the keychain item '<label>'; remove the item in
  Keychain Access, then sign in again". A sign-out fails the same way
  and says "macOS does not let Vapor remove the keychain item
  '<label>'; remove the item in Keychain Access".
- A home directory with no login keychain (a test or a tool with a
  home of its own, a service account): macOS answers a write there
  with a dialog that offers to reset the keychains, so the store looks
  at the default keychain first. `vapor auth login` and the sign-in
  step of `vapor init` fail at once, before they read a token or open
  the browser, with exit status 1 and the reason: run Vapor as a user
  who has logged in to this Mac, or set `VAPOR_SECRETS_COMMAND`. A
  read needs no dialog there: `vapor auth status` says signed-out, and
  the daemon asks for a sign-in, which then gives that reason.
- A locked login keychain: a read and a write fail, and a removal does
  not. A sign-in is therefore refused before it opens the browser or
  removes anything, with "the sign-in of profile '<id>' cannot be
  stored now: the login keychain is locked; unlock it in Keychain
  Access (File > Unlock Keychain "login"), then sign in again". Each
  write looks at the keychain again before its removal. A keychain
  that locks between that look and the add, or an add that fails after
  the removal, still leaves the profile with no sign-in, and the user
  signs in again. For the daemon a locked keychain is a store that
  cannot be asked (below): it waits, asks for no new sign-in, and its
  run reason gives the same way to unlock.
- Without a GUI session (SSH, CI) the keychain refuses any operation
  that would need a prompt with `errSecInteractionNotAllowed`; the
  error surfaces verbatim in `vapor auth` output and in the daemon's
  `Authentication` state.

## Where tokens live on Linux

- With `VAPOR_SECRETS_COMMAND` set, every secret goes through that
  program (next section). This is the headless choice, and it wins
  over the desktop store when set.
- Otherwise, on a desktop with a session bus and `secret-tool`
  (libsecret's CLI, package `libsecret-tools` on Debian and Ubuntu),
  each secret is a Secret Service item with the attributes `service =
  sh.arn.vapor` and `name = <secret name>`, so Seahorse or any keyring
  UI lists every Vapor entry under one search.
- With neither, `vapor auth login` fails with the variable to set
  before anyone signs in: the sign-in would be gone when the command
  ends, and a token is never written to a plaintext file. `vapor
  doctor` names the backend in use.
- Windows has no native store yet; the CLI refuses the same way.

## An external program as the store

`VAPOR_SECRETS_COMMAND` names a program that keeps the secrets, on
macOS and on Linux (owner, 2026-11-29). With no such variable, macOS
keeps the login keychain and a Linux desktop the Secret Service.

- The program is called with four verbs: `<command> get <name>` prints
  the secret, `<command> set <name>` reads it on standard input,
  `<command> delete <name>` removes it, `<command> list` prints one
  name per line. Exit 1 with no output means not found, so a program
  that fails exits with another code. A `pass` wrapper is a few lines
  of shell. The value of the variable is split at spaces: the
  first word is the program, and the others go before the verb. A
  secret is never an argument.
- The daemon and the CLI both call it, so it must work without a
  terminal, and both need the variable in their environment.
  `vapor service install` copies it from its own environment into the
  service definition (the launchd job, the systemd unit), as it does
  for `VAPOR_DIR`, so the daemon that the service starts uses the same
  store as `vapor auth login` in that shell (owner, 2026-12-05). The
  command line is readable in that file, so it must hold no secret:
  name a file or a vault entry that holds it, never the secret itself.
- The service manager starts the daemon with a short PATH of its own
  and none of the variables of the shell. So the install writes the
  program by its full path, found on the PATH of the shell, and the
  program must need nothing else from the shell (a `PASSWORD_STORE_DIR`
  or a `VAULT_ADDR` goes into the program or its arguments). A change
  of the command restarts a daemon that runs, on macOS and Linux.
- An install with no variable (the app at its start, a shell that
  never set it) keeps the command that the job carries, and
  `vapor service install` says so. An empty value takes it out:
  `VAPOR_SECRETS_COMMAND= vapor service install` gives the daemon the
  store of the OS again. Another value replaces it. An uninstall
  removes the job and its command, and says so: an install after it
  with no variable gives the daemon the store of the OS (the app's
  Launch at login switch, off and on, does that).
- `vapor service status` names the store of the installed daemon
  (`secretStore` with `--json`), and the `secret-store` row of
  `vapor doctor` warns when the store of the shell and the store of
  the installed service differ, with the command that fixes it. Both
  name the program by its file name, never its arguments. Both read
  the command from the service file, so one that the service manager
  adds by itself (`launchctl setenv`, an `environment.d` file, a
  drop-in) is not seen: give it through `vapor service install`.
  Doctor compares only with a service of the same runtime directory,
  because each directory keeps its sign-ins apart.
- When the variable is set, the program is the store. The keychain or
  the Secret Service is not read and not written, and `vapord` writes
  no item for the CLI.
- A Mac that already has a sign-in in the keychain: with the variable
  set the daemon does not read it, so the profile asks for a sign-in
  one time, and `vapor auth login` stores the new one in the program.
  The keychain item stays where it is. It is in use again when the
  variable goes, and Keychain Access or `vapor auth logout` with no
  variable removes it.
- A program that answers "not found" gives the sign-in hold (below). A
  program that is missing or that fails is a store that cannot be
  asked: the profile waits with that reason in `vapor status`, as with
  a locked keychain, and asks for no new sign-in, because a new one
  could not be stored either. The `profile:` row of `vapor doctor`
  says that it cannot tell whether the profile is signed in. The
  daemon never uses the store of the OS in its place.
- The daemon gives the program 30 seconds for one answer. Then it ends
  the program and every process of its process group, and the call
  fails as for a program that fails: a profile that holds its tokens
  in memory goes on with them, and one that needs the store waits. The
  daemon logs one WARNING that names the store and the limit, and logs
  it again only after the program answered. A CLI command has no
  limit, `vapor init` included: a person is there to answer the
  program or to stop it.
- The store in use is never hidden. The daemon logs it at each start
  (`Sign-ins are kept in this store`), and the `secret-store` row of
  `vapor doctor` shows it. Both name the file name of the program and
  never its arguments, which can hold anything.
- Windows does not read the variable yet (`docs/tasks/core.md`).

## Token lifecycle policy

- Access tokens refresh proactively 60 seconds before `expiresAtMs`.
- A `401` on an API call triggers one forced refresh + retry before the
  failure is surfaced.
- A refresh keeps the new access token in memory and writes nothing
  into the secret store, which holds the sign-in as the user made it. So
  no refresh can undo a sign-out, or put an old sign-in over a new one,
  whatever the moment. A daemon that starts more than an hour after the
  sign-in asks Google for a token of its own, and so does each look into
  the account for a list of folders.
- Google omits the refresh token in refresh responses; the previous
  refresh token is retained so the chain never breaks. A response that
  holds a new one is the one case in which a refresh writes: only over
  the sign-in that it refreshed, and not after a sign-out or a sign-in
  that the daemon was told of.
- Failure classification (`ProviderErrorKind`):
  - `invalid_grant`, `invalid_client`, `unauthorized_client` →
    `Authentication` (user-action-required; the message names the
    exact command: `vapor auth login`).
  - `temporarily_unavailable`, `server_error`, `slow_down`,
    `rate_limit_exceeded`, any 5xx or 429, or a transport failure →
    `Transient` (bounded retries with backoff through the normal retry
    policy). A busy token endpoint is not a lost sign-in.
  - Any other error code → `Authentication`.
  - The daemon logs a rejected token request as a WARNING with the
    code under `error_code`. The message of the error names the code
    too. Neither holds more of the answer: the `error_description` is
    left out, and a code that does not look like one (lowercase letters
    and `_`, 40 at most) reads as `unknown error`. The `error` in the
    redirect of `vapor auth login` follows the same rule.
- One refresh runs at a time for a profile: two calls that find the
  token expired share one request, and so do the calls that Drive
  answered with `401` for the same token. A dead token endpoint is
  asked one time, not one time for each worker.
- A daemon with no OAuth client (none built in, none in the
  environment) cannot build the provider: the profile is suspended
  with the reason in `vapor status`, and the other profiles keep
  running. That is a build problem, not a sign-in, so it does not use
  the hold below.

## Failure behavior: the sign-in hold

A refused sign-in is a condition of the whole profile, never of one
file, so it holds the profile instead of failing work
(`core/daemon/src/runtime.rs`, `mark_sign_in_required`).

- **What counts.** Any provider call that fails with
  `ProviderErrorKind::Authentication`: the token endpoint answers
  `invalid_grant` or `invalid_client`, a request still gets `401` after
  its one forced refresh, or no token is stored for the profile. A
  `403` never counts; Drive's 403s are rate limits, quota, or
  per-file permissions.
- **While held.** Nothing is leased and the changes feed is not
  polled; ingest keeps recording local changes durably. An intent whose
  transfer hit the refusal goes back to the queue without spending a
  retry attempt.
- **What the user sees.** The profile's `signInRequired` is `true`
  in `vapor status --json`, its run state is `error` with the reason
  `Vapor needs to sign in to Google Drive: sync is on hold until then`,
  `vapor status` prints a `Sign-in required` line with the command
  (`vapor auth login --profile <id>`), and the timeline records a
  `sign-in` entry.
  The daemon logs one WARNING when the hold starts and an INFO line
  when it lifts. A sign-in that is given while the cloud cannot be
  reached ends the ask at the next check: the daemon read the stored
  sign-in, so the reason names the cloud from then on. A sign-in that
  the cloud refuses once it can be reached puts the hold back. A
  sign-in that is given while the profile waits for a cloud folder
  that is missing or replaced ends the ask, and the reason is the wait
  for the folder again. While the user pauses, the status can still
  show a hold of a sync folder, a one-way hold, or a cloud folder
  not reached yet, and after it the ask for a sign-in; sync stays
  paused (`docs/tasks/core.md`). In the macOS app the menu bar mark turns orange, and
  Home of each profile on hold says "Sign in to Google Drive" and has the
  button of the provider, and so has the window of the menu bar. The button
  runs `vapor auth login --profile <id> --browser` from the bundled CLI. When that command fails, its reason
  shows under the button, such as a login keychain
  that is locked.
- **Another sign-in.** The button stays active while the browser has the
  consent page. A press ends the command that waits and starts a new
  one, with a new page. The page of the ended command then leads to a
  refused connection, and only the newest page signs in. Each command
  listens on a port of its own, so the sign-ins of two profiles can
  wait at one time. The app sets no shorter limit: the command ends by
  itself after 30 minutes, and its reason shows under the button. The
  end of the app ends every command that waits.
- **After the consent.** The app opens its main window in front of the
  browser and says that the sign-in is stored, until the daemon has
  read it (below).
- **Recovery.** `vapor auth login` replaces the stored token set and
  tells the daemon. Its check of the cloud root starts at once, reads the
  secret store again, gets through, and lifts the hold. With no such
  message the next root check does it (every 15 seconds). The queue resumes as it
  stood, deletions included, with no restart. The provider also
  remembers the refused refresh token: while the store still holds it,
  a check fails without another token request.
- **Signed out at start.** A daemon that cannot probe the cloud root at
  start treats the root as not yet ensured. The first probe that gets
  through after the sign-in runs the recovery a returning root runs:
  it drops the queued deletions and schedules a whole-scope reconcile,
  which re-derives them from the sync index.
- `vapor auth logout --profile <id>` removes every credential the
  profile holds; `vapor auth status` reports each profile as
  `signed-in`, `signed-out`, or `not-needed` without ever revealing
  token values, a sign-in whose profile does not exist yet as waiting
  (`pending`), and one for the change of a provider as `switching`.
- **A sign-out while the daemon runs.** `vapor auth logout` tells the
  daemon after it removed the credential (`SignInChanged`,
  `docs/architecture/ipc-contracts.md`). The daemon uses the tokens in
  its memory for no request after that, so an upload on its way stops at
  its next part, and the profile holds for a sign-in. The command ends
  when the daemon says so, or after 5 seconds. `vapor auth login` tells
  the daemon the same way, and the hold ends at once.
- **A change that nobody told the daemon of**, such as an item that a
  person removed in Keychain Access. The provider looks at the secret
  store every 30 seconds. A store with no tokens at two looks, 2 seconds
  apart, is a sign-out: the provider stops using the tokens it holds in
  memory, and the profile holds for a sign-in. One look is not enough, because the keychain replaces an
  item by a delete and an add. A store that cannot be asked is not a
  sign-out, and it is no reason to sign in again: a keychain that is
  locked, a keyring that is locked, or a keyring service that gives no
  answer. The provider keeps the tokens it holds in memory, also when
  the cloud refuses the access token and a new one is needed. A daemon
  that starts while the store is locked has no tokens: its profile
  waits, its run reason says that the cloud folder cannot be checked
  and gives the reason from the store, and it reads the sign-in at the
  first check of the cloud folder after the store opens. A profile
  that waits for a sign-in keeps waiting while the store cannot be
  asked, and its run reason gives the reason from the store. A
  store that answers and refuses (an item that names another build) is
  different: there a new sign-in is the way out. A sign-in with another
  account that nobody told the daemon of replaces the tokens in memory at
  the next look.
- `vapor profiles remove <id>` removes every credential of the profile
  with its sync state. A store that cannot be asked keeps the removal
  open, and `vapor profiles list` says so; the next start of the daemon
  tries again. Until the removal is over, `vapor auth login` refuses
  the id, because the removal would delete the new sign-in. A sign-in
  that waited in the browser when its profile was removed keeps no
  token.
- `--profile` names the profile; its provider decides what signing in
  means. With one profile the flag is optional; with several, a command
  that acts on one profile refuses without it and lists the ids.

## A look into the account

The folder steps of an onboarding, `vapor folders list`, `vapor
profiles check`, and `vapor auth account` ask the cloud of a sign-in.
Each look runs in the daemon binary: `vapor` starts `vapord cloud`,
writes the request as JSON on its standard input, and reads the answer
on its standard output. So `vapord` reads the token, as it must on a
build with no team signature, and no token leaves it. A look works
with and without a running daemon, and before the profile exists: it
uses the sign-in stored under the id of the profile, also one that
waits for the first profile or for the change of a provider. A look writes its lines in
`logs/vapord.log` and no other file; `vapor` keeps the picture of the
account that it gives. An access token
that has ended is renewed in memory, and the store keeps the sign-in
as it was. A look ends after 60 seconds. A `vapor` with no `vapord`
next to it looks in its own process.

`vapor auth account` asks Google for the address and the picture of the
account (the `about` resource, `user.emailAddress` and `user.photoLink`),
which the `drive` scope gives. No file and no log keeps the address.

The picture comes from the link that Google gives, which opens it for
everybody who has the link. So the request goes to a host under
`googleusercontent.com`, over HTTPS, and never carries the sign-in, and no
log and no message has the link. When that host sends the request on to
another one, the answer does not count. A picture is a PNG or a JPEG of 256 KB at
most. It lies in `<vapor_dir>/state/pictures/`, for this user alone, for the
Mac app to show in place of the orb of the profile. It goes with the sign-in
(`vapor auth logout`, a new sign-in, a change of the provider) and with the
profile, and `vapor report` does not take it. A small file next to it,
`<profile id>.sign-in`, begins with the first look at the account and goes
with each sign-in and sign-out, so an answer of the cloud that comes late
keeps no picture of the account before. With no picture the profile
keeps its orb.

## Security requirements

- Never log access/refresh tokens or auth headers (the structured
  logger redacts by policy; OAuth error responses log only the error
  code, never the body verbatim).
- Redact sensitive identifiers in auth and provider logs.
- Least-privilege scopes where the product model allows it (see the
  scope rationale above).
- Tokens never enter `vapor.json`, the durable state DB, or support
  bundles. `vapor report` also replaces file and folder names with
  stable codes unless `--keep-paths` is given.
- A token never goes on a command line.

## Operational checklist (per deployment)

- In the Google Cloud console, under the account that owns Vapor's
  client: create a project, enable the Google Drive API, configure the
  consent screen (External; add the test users while it is in
  Testing), and create an OAuth client of type "Desktop app".
- Store the id and secret as the `VAPOR_GDRIVE_CLIENT_ID` and
  `VAPOR_GDRIVE_CLIENT_SECRET` secrets of every `release-<platform>`
  environment, and in your local `.env` for local builds.
- Check a build: `vapor doctor` shows `gdrive-oauth-client: built into
  this build: <id>`.
- Loopback redirects (`http://127.0.0.1:<port>`) need no registration:
  Desktop-app clients accept them.
- Test revoke and re-auth: revoke the grant in the Google account,
  confirm the profile reports `signInRequired` and its queue stays
  put, sign in again, and confirm sync resumes within a root check
  without losing an intent.
