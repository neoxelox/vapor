# Release Incident Playbook

## Purpose

Provide minimum detection, mitigation, and recovery verification steps for release pipeline failures.

## Incident severity

- `SEV-2`: stable release blocked (signing/notarization/publish failure).
- `SEV-3`: prerelease failure or draft asset inconsistency.

## Common failure scenarios

## 1) Missing signing/notarization prerequisites on stable tag

Detection:

- Workflow fails during prerequisite gate or package notarization step.
- Logs indicate missing `VAPOR_SIGN_IDENTITY`, `VAPOR_NOTARY_PROFILE`, or Apple certificate/notary secrets in the `release-macos` environment.

Mitigation:

- Verify secrets exist in the GitHub `release-macos` environment and match the expected certificate/API key inputs.
- Re-run workflow for same tag after secret correction.

Recovery verification:

- Successful run produces `Vapor-macos-arm64.pkg` and the checksum file.
- Release remains draft until maintainer approval.

## 2) Notary service outage or timeout

Detection:

- `xcrun notarytool submit --wait` exits non-zero or times out.

Mitigation:

- Confirm Apple service status and credential validity.
- Retry workflow after backoff.
- Keep release in draft/unpublished state.

Recovery verification:

- Notarization step passes.
- `stapler` succeeds for the app and for the installer, and the uploaded `Vapor-macos-arm64.pkg` holds the stapled app bundle.

## 3) Partial asset upload or mismatched asset set

Detection:

- Release exists but required artifacts are missing.
- Asset names differ from expected set.

Mitigation:

- Re-run workflow for same tag; upload uses `--clobber` replacement semantics.
- If needed, manually remove stale assets and rerun.

Recovery verification:

- Release contains complete expected assets.
- Checksums match uploaded binaries.

## 4) Accidental tag push

Detection:

- Unexpected release workflow triggers from unapproved tag.

Mitigation:

- Immediately set release to draft/unpublished.
- Coordinate with release owner before deleting tag/release.
- Apply tag protection/ruleset corrections.

Recovery verification:

- No public stable release remains for accidental tag.
- Corrective tag policy is documented in follow-up.

## 5) Version/changelog mismatch

Detection:

- Workflow fails changelog version gate.

Mitigation:

- Correct `CHANGELOG.md` through a pull request, then release a new version with the flow of `release-process.md`; do not rewrite the existing release tag.

Recovery verification:

- Release notes section aligns with tagged version.

## 6) The tag step refuses the merged release commit

Detection:

- `./scripts/version.sh tag` says that the merged commit does not hold the tree of `release/v<version>`, or that the checkout has no such branch.
- `./scripts/version.sh tag` says that a later commit on `origin/main` changed `VERSION` after the release commit.

Mitigation:

- Another change reached `main` between the gate and the merge, so the gate did not test the merged tree. Follow the two steps that the refusal prints: run `./scripts/release.sh` on a checkout of the merged commit, then `./scripts/version.sh tag --gated <commit>`.
- A red gate there stops the release. The fix goes through a pull request, and the next release takes the next version, because `main` already holds this one.
- A later commit changed `VERSION`: the release was reverted, or a later release merged first. Do not tag this release. Tag the release that `VERSION` on `main` names.

Recovery verification:

- The tag points at the release commit of `origin/main`, and the release workflow passes preflight.

## 7) A tag on another commit than the release commit

Detection:

- Release preflight fails with "is not the release commit": the tag is on a commit of `main` that holds the same `VERSION` but is not the merge of the release pull request.

Mitigation:

- The run stops before any gate, so no release exists. With the incident owner's approval, delete the tag (`git push origin :refs/tags/v<version>`, then `git tag -d v<version>`), make it again with `./scripts/version.sh tag`, and push the tag alone.

Recovery verification:

- The new run passes preflight.

## 8) A published release lost its installer

Detection:

- Release preflight fails in `./scripts/rollback.sh`. Each line names the release and the asset: it is missing, it does not match `Checksums.txt`, or `Checksums.txt` does not name it.
- "cannot read ... from GitHub" means that GitHub did not answer. Rerun the workflow. When the same asset fails again, treat it as missing.

Mitigation:

- Find out who changed the release, and why. The release workflow never changes a published one.
- Find the original SHA-256 of each asset. The `publish` job of the release run printed `Checksums.txt` in its log. Do not trust the `Checksums.txt` on the release before you compared it with that log.
- `Checksums.txt` is missing or changed: the incident owner uploads it again with the lines of the log. The installers can still be good, so do not withdraw the release for this.
- An installer is missing or changed: get the original from the `release-<platform>` artifact of the release run. The log and the artifact expire, by default after 90 days. When the SHA-256 of the file is the one in the log, the incident owner uploads it again.
- No original exists: users cannot go back to that release. With the incident owner's approval, make it a draft (`gh release edit v<version> --draft`). The check does not read drafts.
- An asset that the log does not name did not come from the release workflow. The incident owner removes it.

Recovery verification:

- `./scripts/rollback.sh` passes, and the rerun of the release workflow passes preflight.

## Incident command checklist

- [ ] Assign incident owner.
- [ ] Record failing run URL and tag.
- [ ] Capture root cause category (secrets, tooling, notarization, asset handling, policy).
- [ ] Apply mitigation and rerun deterministically.
- [ ] Verify artifact integrity and release metadata.
- [ ] Document follow-up hardening actions.
