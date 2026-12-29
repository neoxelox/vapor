#!/usr/bin/env bash
# Looks for private words in what is about to become public: this
# repository is public, and what is pushed stays public (AGENTS.md §6.1).
#
#   usage: words.sh push
#            What a push publishes: each new commit with its lines, the
#            names of its files, its message, and its author, the name of
#            the branch or the tag, and the message of a tag. The pre-push
#            hook runs it (scripts/hooks.sh), and git gives it the list
#            of the push on stdin.
#          words.sh file <file>...
#            A text or any other file, such as the text of a pull request.
#            `-` is stdin.
#
# The list of the words is a file outside the repository, one word or
# phrase on a line, and a line with `#` at its start is a comment. The
# variable VAPOR_PRIVATE_WORDS names the file, and without it the file is
# ~/.config/vapor/private-words.txt. With no such file the script says so
# and finds nothing.
#
# A word counts with any case, and only when no letter stands next to it:
# `idem` is not in `idempotent`, and it is in `idem-2`.
#
# The output never holds a word that it found. It names the place, and the
# line of the list. It ends with status 1 when it found one, and when it
# could not look.
set -euo pipefail

case "${1:-}:$#" in
  push:*) ;;
  file:1 | *:0) set -- unknown ;;
  file:*) ;;
  *) set -- unknown ;;
esac
if [[ "$1" == unknown ]]; then
  echo "usage: $0 push | file <file>..." >&2
  exit 2
fi

LIST="${VAPOR_PRIVATE_WORDS:-${HOME:-}/.config/vapor/private-words.txt}"
if [[ ! -e "$LIST" ]]; then
  echo "[words] no list of private words on this machine (VAPOR_PRIVATE_WORDS): nothing was checked" >&2
  exit 0
fi

# The program comes as an argument, because stdin has the list of the push.
exec python3 -I -c '
import re, subprocess, sys, unicodedata

def stop(text):
    sys.exit(f"[words] {text}. Nothing was checked.")

# An accent can be one character or two, and both look the same.
def plain(text):
    return unicodedata.normalize("NFC", text).casefold()

list_path, mode, arguments = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    with open(list_path, encoding="utf-8-sig") as file:
        lines = [plain(line.strip()) for line in file]
except (OSError, UnicodeDecodeError) as error:
    stop(f"the list of private words cannot be read ({type(error).__name__})")
words = [(number, re.compile(rf"(?<![^\W\d_]){re.escape(line)}(?![^\W\d_])"))
         for number, line in enumerate(lines, 1) if line and not line.startswith("#")]
if not words:
    stop("the list of private words is empty")

found = []

def numbers_in(text):
    text = plain(text)
    return [str(number) for number, word in words if word.search(text)]

def look(text, place):
    numbers = numbers_in(text)
    if numbers:
        found.append((place, numbers))

def look_at_lines(text, place):
    for number, line in enumerate(text.splitlines(), 1):
        look(line, f"{place}, line {number}")

# A name that holds a word is not printed either.
def name_of(path):
    return "a file whose name holds one" if numbers_in(path) else path

def git(*command):
    done = subprocess.run(["git", "-c", "core.quotePath=false", *command], capture_output=True)
    if done.returncode:
        stop(f"git {command[0]} ended with status {done.returncode}")
    return done.stdout.decode("utf-8", "replace")

def look_at_commit(commit):
    short = commit[:12]
    text = git("show", "--no-patch", "--no-show-signature", "--format=%an%n%ae%n%cn%n%ce%n%B", commit).split("\n", 4)
    look("\n".join(text[:4]), f"the author or the committer of commit {short}")
    look_at_lines(text[4], f"the message of commit {short}")
    for path in git("diff-tree", "--root", "-m", "--first-parent", "-r", "-z", "--no-commit-id",
                    "--no-renames", "--diff-filter=d", "--name-only", commit).split("\0"):
        look(path, f"the name of a file of commit {short}")
    # Only what the commit adds, also when a later one takes it out again.
    # `--text` reads the bytes of a picture too.
    path, line, left = "", 0, 0
    for row in git("show", "--format=", "--first-parent", "-m", "--patch", "--text", "--unified=0", "--no-color",
                   "--no-renames", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/",
                   commit).split("\n"):
        hunk = re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", row)
        if hunk:
            line, left = int(hunk[1]), int(hunk[2] or 1)
        elif left == 0 and row.startswith("+++ "):
            path = re.sub(r"^\"?b/|[\"\t]+$", "", row[4:])
        elif row.startswith("+"):
            look(row[1:], f"{name_of(path)}, line {line}, in commit {short}")
            line, left = line + 1, left - 1

def look_at_push():
    commits = []
    for row in sys.stdin.read().splitlines():
        _, local, remote_name, remote = row.split()
        if not local.strip("0"):
            continue
        look(remote_name, "the name of the branch or the tag")
        if git("cat-file", "-t", local).strip() == "tag":
            look_at_lines(git("cat-file", "tag", local), "the message of the tag")
        for commit in git("rev-list", local, "--not", "--remotes").split():
            if commit not in commits:
                commits.append(commit)
    for commit in commits:
        look_at_commit(commit)
    return f"new commits: {len(commits)}"

def look_at_files():
    for path in arguments:
        try:
            if path == "-":
                text = sys.stdin.buffer.read()
            else:
                with open(path, "rb") as file:
                    text = file.read()
        except OSError as error:
            stop(f"{name_of(path)} cannot be read ({type(error).__name__})")
        look_at_lines(text.decode("utf-8", "replace"), name_of(path))
    return f"files: {len(arguments)}"

looked_at = look_at_push() if mode == "push" else look_at_files()
for place, numbers in found:
    lines_of_the_list = ", ".join(numbers)
    print(f"[words] a private word is in {place} (line {lines_of_the_list} of the list)", file=sys.stderr)
if found:
    sys.exit("[words] Take each one out, of an older commit too, before it becomes public.")
print(f"[words] no private word ({looked_at})", file=sys.stderr)
' "$LIST" "$@"
