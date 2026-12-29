#!/usr/bin/env bash
# The lines of the next version. Each pull request writes its own file under
# `.changelogs/`, and the release puts them into CHANGELOG.md, so two pull
# requests never write at one place (.changelogs/README.md).
#
#   ./scripts/changelog.sh check                       the form of each file, and
#                                                      whether this change has one
#   ./scripts/changelog.sh show                        what the next version says
#   ./scripts/changelog.sh waits                       `yes` when a line waits for
#                                                      a version, or `no`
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
  check:1 | show:1 | waits:1 | collect:2 | collect:3) ;;
  *)
    echo "usage: $0 check | show | waits | collect <version> [<YYYY-MM-DD>]" >&2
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
    found = {path.name: path for path in folder.glob("*")} if folder.is_dir() else {}
    # Editors and the Finder leave hidden files.
    found = {name: path for name, path in found.items() if name != "README.md" and (name[0] != "." or name.endswith(".md"))}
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
    """The text before the first `### `, and each section as its name and its text.
    A list, because a person can write one name two times."""
    first, *others = re.split(r"^### (.+)$", text, flags=re.M)
    return first.strip("\n"), [[name.strip(), body.strip("\n")] for name, body in zip(others[0::2], others[1::2])]


def parts(text):
    """The changelog up to `Unreleased`, its body, and the versions after it."""
    found = re.search(r"^## \[Unreleased\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.M | re.S)
    if not found:
        sys.exit("[changelog] CHANGELOG.md has no section [Unreleased]")
    return text[: found.start(1)], found[1], text[found.end(1) :]


def put(sections, name, lines):
    """The lines after the last one of the section, or in a new section at the end.
    One that stands there word for word does not come again: the release was
    prepared before, or it was stopped in the middle."""
    there = {line for _, body in sections for line in body.splitlines() if line.startswith("- ")}
    new = [line for line in lines if line not in there]
    section = next((section for section in sections if section[0] == name), None)
    if section is None:
        if new:
            sections.append([name, "\n".join(new)])
        return
    said = section[1].splitlines()
    at = max((at + 1 for at, line in enumerate(said) if line.startswith("- ")), default=len(said))
    while at < len(said) and said[at].startswith("  "):
        at += 1
    section[1] = "\n".join(said[:at] + new + said[at:])


def new_section(waiting, more):
    """What waits in `Unreleased` and in the files, in the usual order."""
    sections = []
    for name, body in waiting:
        put(sections, name, body.splitlines())
    for name in SECTIONS:
        put(sections, name, more.get(name, []))
    return sorted(sections, key=lambda section: SECTIONS.index(section[0]) if section[0] in SECTIONS else len(SECTIONS))


def written(first, sections):
    return "\n\n".join(filter(None, [first, *(f"### {name}\n\n{body}" for name, body in sections)]))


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
    if re.search(r"\.md$|/tests/|/Tests/|(^|/|_)tests\.rs$|/(contract|fake)\.rs$", path):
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
    before = git("show", f"{base}:CHANGELOG.md")
    now = changelog.read_text(encoding="utf-8")
    # The pull request of a release writes the section of its version and takes the
    # files away. A revert of one changes the version too, and brings them back.
    heading = f"\n## [{(root / 'VERSION').read_text(encoding='utf-8').strip()}]" if "VERSION" in changed else None
    if heading and before is not None and heading in now and heading not in before:
        left = [path.name for path in files()]
        return ([f"a release leaves no file under .changelogs/: {', '.join(left)}"] if left else []), on_github
    wrong = []
    a_line_there = before is not None and bool(lines_of_unreleased(now) - lines_of_unreleased(before))
    # Only a new file: a change of one that is there takes the line of another change.
    a_file = any(status == "A" and path.startswith(".changelogs/") for path, status in changed.items())
    if a_line_there and not A_LINE_THERE_COUNTS:
        wrong.append("a new line goes into a file under .changelogs/, and not into CHANGELOG.md")
    elif a_line_there and a_file and "VERSION" not in changed:
        wrong.append("the line stands in CHANGELOG.md and in a file, so a release has it two times: leave the file")
    if not (a_file or a_line_there and A_LINE_THERE_COUNTS) and (what := sorted(filter(ships, changed))):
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

if mode == "waits":
    print("yes" if files() or any(body for _, body in waiting) else "no")
    sys.exit(0)
if mode == "show":
    print(written("", new_section(waiting, more)) or "[changelog] nothing yet")
    sys.exit(0)

version, date = rest[0], rest[1] if len(rest) > 1 else datetime.date.today().isoformat()
if not re.fullmatch(r"\d{4}-\d\d-\d\d", date):
    sys.exit("[changelog] a date is YYYY-MM-DD")
heading = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", versions, re.M | re.S)
if heading:
    # A person wrote a part of it already, so their text and its order stay, and
    # the lines go into the sections that are there.
    first, there = blocks(heading[1])
    for name, body in new_section(waiting, more):
        put(there, name, body.splitlines())
    body = written(first, there)
    versions = versions[: heading.start(1)] + f"\n{body}\n\n" + versions[heading.end(1) :]
else:
    body = written("", new_section(waiting, more))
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
