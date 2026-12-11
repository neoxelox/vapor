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

- The last step of the `publish` job, `./scripts/rollback.sh --draft <tag>`, fails and names each asset that is missing, changed, or not in `Checksums.txt`.
- The same command fails by hand, before the publish.

Mitigation:

- Do not publish the draft. A published release cannot be corrected (scenario 8).
- Re-run workflow for same tag; upload uses `--clobber` replacement semantics on a draft.
- If needed, manually remove stale assets from the draft and rerun.

Recovery verification:

- `./scripts/rollback.sh --draft <tag>` passes.

## 4) Accidental tag push

Detection:

- Unexpected release workflow triggers from unapproved tag.

Mitigation:

- Cancel the run, or refuse the approval of its release environment. The workflow makes a draft only, so do not publish it.
- Coordinate with release owner before deleting the tag or the draft.
- A release that was published for the tag is locked and cannot go back. It is handled as scenario 8.
- Apply tag protection/ruleset corrections.

Recovery verification:

- No release was published for the accidental tag, or scenario 8 is done.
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

## 8) A published release has a wrong file, or a person deleted it

Nothing repairs a published release. GitHub refuses a new, a changed, or a removed file, and the tag does not move (`release-process.md`, "Immutable releases"). The way out is a new version.

Detection:

- `./scripts/rollback.sh` fails, by hand after the publish or in the preflight of a later release. Each line names the release and the asset: it is missing, it does not match `Checksums.txt`, or `Checksums.txt` does not name it. The draft had this fault when it was published.
- "cannot read ... from GitHub" says nothing about the release, because GitHub did not give an answer. Wait, then run the check again. Delete nothing for this line.
- A wrong build with the right checksums passes that check. A report of a user or a test of the installer finds it.
- A deleted release also passes it. `CHANGELOG.md` has the version, and `gh release view v<version>` does not find the release. This is no sign of an incident for `0.2.0-alpha.3` and earlier, which have no release on GitHub, or for a version that step 4 withdrew.

Mitigation, for a wrong file:

1. The incident owner puts a warning at the top of the notes at once: what is wrong, and which earlier version to install (`gh release edit v<version> --notes-file <file>`). When the release has the mark "latest", the incident owner gives the mark to the last good stable release (`gh release edit v<good version> --latest`).
2. Find how the draft got the fault. A fault in the code or in the workflow is fixed through a pull request.
3. Prepare a new version with the flow of `release-process.md`, up to and including `./scripts/version.sh tag`. Its `CHANGELOG.md` section, which becomes its notes, names the version that it replaces and why. The section of the replaced version stays.
4. Only when `./scripts/rollback.sh` refuses the bad release: it stops the preflight of the new version too, so it has to go first. The incident owner does this by hand, directly before the push of the new tag. No script and no agent deletes a release.
   - Record the tag, its commit, and the lines of `Checksums.txt` from the log of the `publish` job. The log expires, by default after 90 days. Do not take the lines from the `Checksums.txt` of the bad release.
   - Delete the release on its page on GitHub. Keep the git tag.
5. Push the tag of the new version, and publish its draft.

A bad release that `./scripts/rollback.sh` accepts stays, with its warning.

When the preflight of a later release finds the fault, the tag of the new version is pushed already, so no other version is needed. The incident owner does step 1 and the two actions of step 4, then reruns the failed run. The notes of the new version come from its tag, so the incident owner adds the replaced version and the reason to the draft by hand, before the publish.

Mitigation, for a release that a person deleted:

- Find out who deleted it, and why. It cannot come back: GitHub does not let a tag name of an immutable release be used again. Release a new version, as in steps 3 and 5.

What a user sees:

- Until the deletion: the release with the warning at the top of its notes. A missing installer cannot be downloaded.
- Between the deletion and the publish of the new version: the page and the files of the withdrawn version are gone, and the first release in the list is the one before it. That lasts for one run of the release workflow, which takes more than an hour and waits for an approval. The mark "latest" goes to the newest stable release that is left. A prerelease never gets it, so there can be none.
- An installed Vapor keeps working. It has no update check, so it does not tell its user about the withdrawn version.
- The git tag stays, so GitHub still offers the source code of that version. GitHub's documents say that the tag can be deleted after its release, and that its name cannot be used again in either case.

Not checked, because no release of Vapor has been through this: how GitHub refuses a new release on the old tag name, and whether a published release can go back to a draft. GitHub's documents do not name a way back, so do not count on one.

Recovery verification:

- The release workflow of the new version passes preflight. After the publish, `./scripts/rollback.sh` passes and names the new version.
- `gh release view v<new version> --json isImmutable` says `true`.
- The notes of the new version name the version that it replaces.

## Incident command checklist

- [ ] Assign incident owner.
- [ ] Record failing run URL and tag.
- [ ] Capture root cause category (secrets, tooling, notarization, asset handling, policy).
- [ ] Apply mitigation and rerun deterministically.
- [ ] Verify artifact integrity and release metadata.
- [ ] Document follow-up hardening actions.
