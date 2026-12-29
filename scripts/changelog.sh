#!/usr/bin/env bash
# The lines of the next version. Each pull request writes its own file under
# `.changelogs/`, and the release puts them into CHANGELOG.md, so two pull
# requests never write at one place (.changelogs/README.md).
#
#   ./scripts/changelog.sh check                       the form of each file, and
#                                                      whether this change has one
#   ./scripts/changelog.sh show                        what the next version says
#   ./scripts/changelog.sh collect <version> [<date>]  the files into the section
#                                                      of the version, and away
#
# `lint.sh` runs `check`, and `version.sh` runs `collect` for a release.
#
# On a pull request `check` is red for a change of what ships that has no file.
# On a contributor's machine it only says so, because the change is not complete
# yet.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

case "${1:-}:$#" in
  check:1 | show:1 | collect:2 | collect:3) ;;
  *)
    echo "usage: $0 check | show | collect <version> [<YYYY-MM-DD>]" >&2
    exit 2
    ;;
esac

# Git tells a hook where its repository is, and the program below asks git.
python3 -I -X utf8 - "$ROOT_DIR" "$@" <<'PY'
import datetime, os, pathlib, re, subprocess, sys

root, mode, *rest = sys.argv[1:]
root = pathlib.Path(root)
folder, changelog = root / ".changelogs", root / "CHANGELOG.md"
SECTIONS = ["Added", "Changed", "Fixed", "Removed"]
NOTHING = "Nothing that a user notices: "
MOST = 300
# The pull requests that were open on 2026-12-29 have their line in CHANGELOG.md, and
# it counts like a file. When the last of them is merged, this goes, and what it holds
# back is red.
A_LINE_THERE_COUNTS = True
FORM = (
    "A file has `### Added`, `### Changed`, `### Fixed`, or `### Removed`, and under it lines that begin with `- `. "
    f"Or it has the one line `{NOTHING}<why>`."
)


def git(*args):
    run = subprocess.run(["git", "-C", str(root), "-c", "core.quotePath=false", *args], capture_output=True)
    return run.stdout.decode("utf-8", "replace") if run.returncode == 0 else None


def files():
    """In the order of the merges. One that is not in a commit yet comes last."""
    found = {path.name: path for path in folder.glob("*") if path.name not in ("README.md", ".DS_Store")} if folder.is_dir() else {}
    log = git("log", "--reverse", "--diff-filter=A", "--format=", "--name-only", "--", ".changelogs") or ""
    merged = [name.rpartition("/")[2] for name in log.splitlines()]
    # A name that came two times counts by its last time.
    order = {name: at for at, name in enumerate(merged)}
    return sorted(found.values(), key=lambda path: (order.get(path.name, len(merged)), path.name))


def read(path):
    """The lines of a file by section, or the reasons why its form is wrong."""
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]*\.md", path.name) or not path.is_file():
        return {}, ["the name is the one of the branch, with a-z, 0-9, and -, and ends with .md"]
    lines = [line.rstrip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    if len(lines) == 1 and lines[0].startswith(NOTHING) and lines[0] != NOTHING.strip():
        return {}, []
    said, section, wrong = {}, None, []
    for line in lines:
        if line.startswith("### ") and line[4:] in SECTIONS and line[4:] not in said:
            section = said.setdefault(line[4:], [])
        elif line.startswith("- ") and section is not None:
            section.append(line)
            if len(line) > MOST + 2:
                wrong.append(f"a line has {len(line) - 2} characters, and {MOST} is the most: {line[:60]}...")
        else:
            wrong.append(f"this line has another form: {line[:80]}")
    if not said or not all(said.values()):
        wrong.append("a section has at least one line")
    return said, wrong


def blocks(text):
    """The text before the first `### `, and the text of each section by its name."""
    first, *others = re.split(r"^### (.+)$", text, flags=re.M)
    return first.strip("\n"), {name.strip(): body.strip("\n") for name, body in zip(others[0::2], others[1::2])}


def parts(text):
    """The changelog up to `Unreleased`, its body, and the versions after it."""
    found = re.search(r"^## \[Unreleased\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.M | re.S)
    if not found:
        sys.exit("[changelog] CHANGELOG.md has no section [Unreleased]")
    return text[: found.start(1)], found[1], text[found.end(1) :]


def merged(sections, more):
    """`sections` with the lines of `more` at the end of each, in the usual order."""
    out = dict(sections)
    for name in SECTIONS:
        if more.get(name):
            out[name] = "\n".join(filter(None, [out.get(name, ""), *more[name]]))
    usual = [name for name in SECTIONS if name in out]
    return {name: out[name] for name in usual + [name for name in out if name not in SECTIONS]}


def written(first, sections):
    return "\n\n".join(filter(None, [first, *(f"### {name}\n\n{body}" for name, body in sections.items())]))


def of_files():
    said = {}
    for path in files():
        lines, wrong = read(path)
        if wrong:
            sys.exit(f"[changelog] {path.name}: {wrong[0]}\n[changelog] {FORM}")
        for name, more in lines.items():
            said.setdefault(name, []).extend(more)
    return said


def ships(path):
    """Whether a user gets this file. A test and a document reach nobody."""
    if re.search(r"\.md$|/tests/|/Tests/|(^|/|_)tests\.rs$", path):
        return False
    # Of the artwork, these three folders are for the people who draw it, the site, and
    # the page on GitHub.
    if re.match(r"assets/(?!source/|web/|github/)", path):
        return True
    return bool(re.match(r"(core|apps)/|scripts/(build|resources|rust/shipping|swift/build)\.sh$", path))


def lines_of_unreleased(text):
    return {line for line in parts(text)[1].splitlines() if line.startswith("- ")}


def of_this_change():
    """What is wrong with the change as a whole, and whether that is red."""
    on_github = os.environ.get("GITHUB_EVENT_NAME") == "pull_request"
    if on_github:
        # The checkout is the merge, and its first parent is `main`.
        if git("rev-parse", "--verify", "--quiet", "HEAD^2") is None:
            return ["this checkout does not have both parents of the merge (fetch-depth)"], True
        base, against = "HEAD^1", ["HEAD^1", "HEAD"]
    elif os.environ.get("GITHUB_ACTIONS"):
        return [], True
    else:
        base = (git("merge-base", "HEAD", "origin/main") or "").strip()
        if not base:
            return [], False
        against = ["--cached", base]
    changed = {}
    for line in (git("diff", "--name-status", "--no-renames", *against) or "").splitlines():
        status, _, path = line.partition("\t")
        changed[path] = status
    # The pull request of a release takes the files away.
    if "VERSION" in changed:
        left = [path.name for path in files()]
        return ([f"a release leaves no file under .changelogs/: {', '.join(left)}"] if left else []), on_github
    wrong, a_line_there = [], False
    before = git("show", f"{base}:CHANGELOG.md")
    if "CHANGELOG.md" in changed and before is not None:
        a_line_there = bool(lines_of_unreleased(changelog.read_text(encoding="utf-8")) - lines_of_unreleased(before))
        if a_line_there and not A_LINE_THERE_COUNTS:
            wrong.append("a new line goes into a file under .changelogs/, and not into CHANGELOG.md")
    has_file = any(path.startswith(".changelogs/") and status != "D" for path, status in changed.items())
    has_file = has_file or a_line_there and A_LINE_THERE_COUNTS
    if not has_file and (what := sorted(filter(ships, changed))):
        wrong.append(f"this changes what ships ({what[0]}) and has no file under .changelogs/. {FORM}")
    return wrong, on_github


if mode == "check":
    red = False
    for path in files():
        for reason in read(path)[1]:
            print(f"[changelog] .changelogs/{path.name}: {reason}", file=sys.stderr)
            red = True
    if red:
        sys.exit(f"[changelog] {FORM}")
    reasons, counts = of_this_change()
    for reason in reasons:
        print(f"[changelog] {'' if counts else 'before the pull request opens: '}{reason}", file=sys.stderr)
    sys.exit(1 if reasons and counts else 0)

more = of_files()
text = changelog.read_text(encoding="utf-8")
head, unreleased, versions = parts(text)
intro, waiting = blocks(unreleased)

if mode == "show":
    print(written("", merged(waiting, more)) or "[changelog] nothing yet")
    sys.exit(0)

version, date = rest[0], rest[1] if len(rest) > 1 else datetime.date.today().isoformat()
if not re.fullmatch(r"\d{4}-\d\d-\d\d", date):
    sys.exit("[changelog] a date is YYYY-MM-DD")
heading = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", versions, re.M | re.S)
if heading:
    # A person wrote a part of it already, so the lines go into its sections.
    first, there = blocks(heading[1])
    moved = {name: [body] for name, body in waiting.items() if name in SECTIONS}
    there |= {name: body for name, body in waiting.items() if name not in SECTIONS and name not in there}
    body = written(first, merged(merged(there, moved), more))
    versions = versions[: heading.start(1)] + f"\n{body}\n\n" + versions[heading.end(1) :]
else:
    body = written("", merged(waiting, more))
    if not body:
        sys.exit(f"[changelog] nothing changed since the last version, so [{version}] has no line")
    versions = f"## [{version}] - {date}\n\n{body}\n\n{versions}"
with open(changelog, "w", encoding="utf-8", newline="\n") as out:
    out.write(f"{head}\n{intro}\n\n{versions}" if intro else f"{head}\n{versions}")
gone = files()
for path in gone:
    path.unlink()
print(f"[changelog] {sum(map(len, more.values()))} lines of {len(gone)} files are in the section [{version}]")
PY
