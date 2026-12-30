#!/usr/bin/env bash
# Looks for private words in what is about to become public: this
# repository is public, and what is pushed stays public (AGENTS.md §6.1).
#
#   usage: words.sh push <remote>
#            What a push publishes: each commit that no branch of the remote
#            has, with the lines and the names of files that it adds, its
#            message, and its author, the name of the branch or the tag, and
#            the message of a tag. Of a merge it is what the merge itself
#            wrote. The pre-push hook runs it (scripts/hooks.sh), and git
#            gives it the list of the push on stdin.
#          words.sh file <file>...
#            A text or any other file, such as the text of a pull request.
#            `-` is stdin. Words about the usage of a model count too, with
#            no line of the list: such a text names the model that reviewed,
#            and not why (the skill vapor-pr).
#
# The list of the words is a file outside the repository, one word or
# phrase on a line, and a line with `#` at its start is a comment. The
# variable VAPOR_PRIVATE_WORDS names the file, and without it the file is
# ~/.config/vapor/private-words.txt. With no such file the script says so
# and finds nothing.
#
# A word counts with any case. A letter at its begin or its end counts only
# with no other letter next to it: `idem` is not in `idempotent`, and it is
# in `idem-2`. A space in a phrase is any space, also the end of a line.
#
# The output never holds a word that it found. It names the place, and the
# line of the list. It ends with status 1 when it found one, and when it
# could not look.
set -euo pipefail

if [[ $# -lt 2 || ! ("$1:$#" == push:2 || "$1" == file) ]]; then
  echo "usage: words.sh push <remote> | file <file>..." >&2
  exit 2
fi

LIST="${VAPOR_PRIVATE_WORDS:-${HOME:-}/.config/vapor/private-words.txt}"
if [[ ! -e "$LIST" && ! -L "$LIST" ]]; then
  echo "[words] no list of private words on this machine (VAPOR_PRIVATE_WORDS): nothing was checked" >&2
  exit 0
fi

# The program comes as an argument, because stdin has the list of the push.
exec python3 -I -c '
import ast, codecs, re, subprocess, sys, unicodedata

def stop(text):
    sys.exit(f"[words] {text}. Nothing was checked.")

# What is no UTF-8 is read as Latin-1. UTF-16 has a mark at its start, and a
# part of such a file is what is left with no NUL.
codecs.register_error("latin-1", lambda error: (error.object[error.start:error.end].decode("latin-1"), error.end))
def text_of(data):
    if data.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        return data.decode("utf-16", "replace")
    return data.decode("utf-8", "latin-1").replace("\0", "")

# An accent can be one character or two, and both look the same.
def plain(text):
    return unicodedata.normalize("NFC", text).casefold()

LETTER = r"[^\W\d_]"
def pattern(entry):
    begin = f"(?<!{LETTER})" if entry[0].isalpha() else ""
    end = f"(?!{LETTER})" if entry[-1].isalpha() else ""
    return re.compile(begin + r"\s+".join(map(re.escape, entry.split())) + end)

list_path, mode, arguments = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    with open(list_path, encoding="utf-8-sig") as file:
        lines = [plain(line.strip()) for line in file]
except (OSError, UnicodeDecodeError) as error:
    stop(f"the list of private words cannot be read ({type(error).__name__})")
words = [(number, max(line.split(), key=len), pattern(line))
         for number, line in enumerate(lines, 1) if line and not line.startswith("#")]
if not words:
    stop("the list of private words is empty")

found = {}

# The words of the list that are in the text, each with its places. A plain
# search for a part of the word is a hundred times faster than the pattern,
# and most words are in no text.
def hits_in(text):
    text = plain(text)
    for number, part, word in words:
        if part in text:
            yield number, sorted({text.count("\n", 0, hit.start()) for hit in word.finditer(text)})

def look(text, place):
    for number, lines in hits_in(text):
        if lines:
            found.setdefault(place, []).append(str(number))

# A block of lines, because a phrase can go on in the next one.
def look_at_lines(text, place, first=1, after=""):
    for number, lines in hits_in(text):
        for line in lines:
            found.setdefault(f"{place}, line {first + line}{after}", []).append(str(number))

# A name that holds a word is not printed either.
def name_of(path):
    shown = "".join(letter if letter.isprintable() else "?" for letter in path)
    if any(lines for name in (path, shown) for _, lines in hits_in(name)):
        return "a file whose name holds one"
    return shown

def git(*command):
    done = subprocess.run(["git", *command], capture_output=True)
    if done.returncode:
        stop(f"git {command[0]} ended with status {done.returncode}")
    return done.stdout

# `--remerge-diff`: a merge brings what other commits wrote, and each of them
# is new and looked at, or public. Only what the merge wrote itself counts.
SHOW = ["-c", "core.quotePath=true", "show", "--format=", "--remerge-diff", "--no-renames", "--no-color", "--no-show-signature"]

def look_at_commit(commit):
    of_it = f"commit {commit[:12]}"
    # Git does not say what such a merge wrote itself.
    if len(git("rev-list", "--no-walk", "--parents", commit).split()) > 3:
        stop(f"{of_it} joins more than two branches")
    text = text_of(git("show", "--no-patch", "--no-show-signature", "--format=%an%n%ae%n%cn%n%ce%n%B", commit)).split("\n", 4)
    look("\n".join(text[:4]), f"the author or the committer of {of_it}")
    look_at_lines(text[4], f"the message of {of_it}")
    for path in git(*SHOW, "-z", "--name-only", "--diff-filter=A", commit).split(b"\0"):
        look(text_of(path), f"the name of a file of {of_it}")
    # Only what the commit adds, also when a later one takes it out again.
    # `--text` reads the bytes of a picture too.
    path, first, added = "", 0, []
    for row in git(*SHOW, "--patch", "--text", "--unified=0", "--inter-hunk-context=0", "--no-ext-diff", "--no-textconv",
                   "--src-prefix=a/", "--dst-prefix=b/", commit).split(b"\n") + [b"@@"]:
        if row.startswith(b"+") and added is not None:
            added.append(row[1:])
        elif row.startswith(b"@@"):
            look_at_lines(text_of(b"\n".join(added or [])), name_of(path), first, f", in {of_it}")
            hunk = re.match(rb"@@ -\S+ \+(\d+)", row)
            first, added = int(hunk[1]) if hunk else 0, []
        elif row.startswith(b"diff --git "):
            look_at_lines(text_of(b"\n".join(added or [])), name_of(path), first, f", in {of_it}")
            added = None
        elif row.startswith(b"+++ "):
            # A name with a quote, a control character, or an accent is in quotes.
            name = row[4:].rstrip(b"\t").decode("ascii")
            path = text_of(ast.literal_eval("b" + name) if name.startswith("\"") else name.encode())[2:]

def look_at_push():
    commits = []
    for row in text_of(sys.stdin.buffer.read()).splitlines():
        _, local, remote_name, _ = row.split()
        if not local.strip("0"):
            continue
        look(remote_name, "the name of the branch or the tag")
        while (kind := git("cat-file", "-t", local).strip()) == b"tag":
            tag = text_of(git("cat-file", "tag", local))
            look_at_lines(tag, "the message of the tag")
            local = tag.split()[1]
        if kind != b"commit":
            stop("the push holds a name for something that is no commit")
        for commit in git("rev-list", local, "--not", f"--remotes={arguments[0]}").decode().split():
            if commit not in commits:
                commits.append(commit)
    for commit in commits:
        look_at_commit(commit)
    return f"new commits: {len(commits)}"

# Whether a sentence says that a model has no usage left. Google Drive and a disk
# have a quota too, and a text about them can name its reviewer in the same sentence.
SENTENCE = re.compile(r"(?:(?![.?!]\s|\||\n\s*(?:\n|[-*#]|\d+\.\s)).)+", re.S)
MODEL = r"\b(?:gemini|claude|opus|fable|sonnet|neon|codex|gpt|reviewers?|other\s+(?:one|model|family|provider))\b"
NONE_LEFT = re.compile(MODEL + r"(?:(?!\b(?:drive|disk|volume|cloud)\b).){0,60}?\b(?:(?:ha[ds]|have)\s+no\s+(?:usage|quota)"
                       r"|(?:out\s+of|reached|hit)\s+(?:its\s+|the\s+|a\s+)?(?:usage|quota|rate\s+limit)(?!\s+of\s+)|usage\s+(?:limit|left))\b", re.S)
USED_UP = re.compile(r"\bquotas?\b.{0,40}?\b(?:error|ended|empty|out|back|used\s+up|exhausted|exceeded)\b"
                     r"|\b(?:stopped|failed|had)\b.{0,20}\bquota\b|\bno\b.{0,60}\bha[ds]\s+quota\b"
                     r"|\bno\s+(?:usage|quota)\s+left\b|\busage\s+(?:was|is)\s+used\s+up\b", re.S)
OF_VAPOR = re.compile(r"\b(?:drive|disk|volume|cloud|cpu|memory)\b")

def names_the_usage(sentence):
    named = re.search(MODEL + r"|\bfamily\b", sentence) and USED_UP.search(sentence)
    return NONE_LEFT.search(sentence) or named and not OF_VAPOR.search(sentence)

usage = []

def look_at_files():
    for path in arguments:
        try:
            if path == "-":
                data = sys.stdin.buffer.read()
            else:
                with open(path, "rb") as file:
                    data = file.read()
        except OSError as error:
            stop(f"{name_of(path)} cannot be read ({type(error).__name__})")
        text = plain(text_of(data))
        look_at_lines(text, name_of(path))
        for sentence in SENTENCE.finditer(text):
            words_of_it = sentence[0].lstrip()
            if names_the_usage(words_of_it):
                line = text.count("\n", 0, sentence.end() - len(words_of_it)) + 1
                usage.append(f"{name_of(path)}, line {line}")
    return f"files: {len(arguments)}"

looked_at = look_at_push() if mode == "push" else look_at_files()
for place, numbers in found.items():
    lines_of_the_list = ", ".join(numbers)
    print(f"[words] a private word is in {place} (line {lines_of_the_list} of the list)", file=sys.stderr)
for place in usage:
    print(f"[words] the usage of a model is named in {place}: name only the model that reviewed", file=sys.stderr)
if found or usage:
    sys.exit("[words] Take each one out, of an older commit too, before it becomes public.")
print(f"[words] no private word ({looked_at})", file=sys.stderr)
' "$LIST" "$@"
