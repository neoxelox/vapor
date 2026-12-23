#!/usr/bin/env bash
# Checks that a user can still go back to each published release.
#
# A rollback is the install of an older installer, and the GitHub
# release is the one place that keeps that file. So each published
# release has to hold its installers and a Checksums.txt that names
# every asset with the SHA-256 that GitHub computed for it. It cannot
# see a release that a person deleted.
#
# `--draft <tag>` checks the draft of one tag in place of the published
# releases. Once it is published, nothing in it can be corrected.
#
# `--last <asset>` checks nothing. It prints the tag of the newest
# published release that holds the asset, prereleases included, or
# nothing when no published release holds it.
#
# It reads the releases of the repository of this checkout with `gh`,
# and changes nothing. Release preflight runs it, the publish job runs
# it on the draft that it made, and the release gate asks it for the
# last installer.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

if (($# > 0)) && [[ $# != 2 || ("$1" != "--draft" && "$1" != "--last") || -z "$2" ]]; then
  echo "usage: ./scripts/rollback.sh [--draft <tag> | --last <asset>]" >&2
  exit 2
fi

if ! command -v gh >/dev/null; then
  echo "[rollback] cannot read the list of releases: gh is not installed" >&2
  exit 1
fi

python3 - "$@" <<'PY'
import json
import subprocess
import sys

# gh fills in the owner and the name of the repository.
RELEASES = "repos/{owner}/{repo}/releases"
CHECKSUMS = "Checksums.txt"


def read(what, *arguments):
    answer = subprocess.run(["gh", "api", *arguments], capture_output=True, text=True)
    if answer.returncode != 0:
        raise SystemExit(f"[rollback] cannot read {what} from GitHub: {answer.stderr.strip()}")
    return answer.stdout


def problems_of(release):
    assets = {asset["name"]: asset for asset in release["assets"]}
    checksums = assets.pop(CHECKSUMS, None)
    if checksums is None:
        return [f"{CHECKSUMS} is missing"]
    expected = {}
    for line in read(
        f"{CHECKSUMS} of {release['tag_name']}",
        "-H",
        "Accept: application/octet-stream",
        f"{RELEASES}/assets/{checksums['id']}",
    ).splitlines():
        digest, _, name = line.partition("  ")
        expected[name] = f"sha256:{digest}"

    problems = []
    if not any(name.startswith("Vapor-") for name in expected):
        problems.append(f"{CHECKSUMS} names no installer")
    for name in sorted(expected.keys() | assets.keys()):
        if name not in assets:
            problems.append(f"{name} is missing")
        elif name not in expected:
            problems.append(f"{name} is not in {CHECKSUMS}")
        elif assets[name].get("digest") != expected[name]:
            problems.append(f"{name} does not match {CHECKSUMS}")
    return problems


option, value = sys.argv[1:] or ("", "")
# The output of `--last` is the tag and nothing else.
if option != "--last":
    print("[rollback] reads the releases on GitHub; it changes and removes nothing", flush=True)
pages = json.loads(read("the list of releases", "--paginate", "--slurp", f"{RELEASES}?per_page=100"))
releases = [release for page in pages for release in page]
published = [release for release in releases if not release["draft"]]
if option == "--last":
    holders = [release for release in published if value in (asset["name"] for asset in release["assets"])]
    if holders:
        print(max(holders, key=lambda release: release["published_at"])["tag_name"])
    raise SystemExit(0)

if option == "--draft":
    draft_tag = value
    chosen = [release for release in releases if release["draft"] and release["tag_name"] == draft_tag]
    if not chosen:
        raise SystemExit(f"[rollback] there is no draft of {draft_tag}, or the sign-in of gh cannot see drafts")
    consequence = "do not publish this draft"
else:
    chosen = published
    if not chosen:
        print("[rollback] no release is published, so there is none to go back to yet")
    consequence = "a user cannot go back to a release above"

damaged = False
for release in chosen:
    problems = problems_of(release)
    damaged = damaged or bool(problems)
    for problem in problems:
        print(f"[rollback] {release['tag_name']}: {problem}")
    if not problems:
        print(f"[rollback] {release['tag_name']}: every installer is there and matches {CHECKSUMS}")

if damaged:
    raise SystemExit(
        f"[rollback] {consequence};"
        " docs/operations/release-incident-playbook.md says what to do"
    )
PY
