#!/usr/bin/env bash
set -euo pipefail

# Checks that the titles of the Mac app are in title case (AGENTS.md
# §8.7): each button, menu item, pop-up item, tab, window, section, and
# notification. It reads which catalog keys are titles from the Swift
# sources, so there is no list of keys to keep. It does not see a label
# or a sentence in title case, the title of a sheet, a kind of control
# that CONTROL below does not name, or a text that the catalog does not
# hold.
#
# It also checks that a text of one sentence has no full stop at its end.
# With more than one sentence, the last one has it. The check does not see
# one that is missing between two sentences.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

PYTHONUTF8=1 python3 - "$ROOT_DIR" <<'PY'
import json
import re
import sys
from pathlib import Path

# A short word takes a capital only as a part of a verb: "Sign In to
# Google Drive", but "Show in Finder". A new verb of this kind goes here.
PHRASAL_VERBS = {"set up", "sign in", "sign out", "start up", "turn off", "turn on"}
# The three directions of a profile are values that stand in a pop-up, in a
# list, and in a sentence, with the same words in each (owner, 2026-12-26).
VALUES = {f"profiles_settings_mode_{mode}" for mode in ("two_way", "pull_only", "push_only")}
LOWERCASE = set(
    "a an the and but or nor for yet so as to at by from in into of off on onto out over up with".split()
)

# What stands before the text of a control.
CONTROL = re.compile(
    r"\bButton\(|\baddButton\(withTitle:|\bbutton:\s*(?=\")|\bNSMenuItem\(title:"
    r"|\.tabItem\s*\{\s*Label\(|\bText\("
    r"|\bWindow\(|\.navigationTitle\(|\bSection\(|\bRowGroup\(|\bPageHeader\("
)
MENU_ITEM = re.compile(r"\btitle:\s*(?=\w+\()|\bsyncItem\(")
NOTIFICATION = re.compile(r"notification_\w*title")

# A string, which stays, or a comment, which goes.
COMMENT = re.compile(r'("(?:\\.|[^"\\\n])*")|//[^\n]*|/\*.*?\*/', re.S)

root = Path(sys.argv[1])
catalog = json.loads((root / "assets/locales/en.json").read_text(encoding="utf-8"))
sources = {
    path: COMMENT.sub(
        lambda found: found[1] or "\n" * found[0].count("\n"), path.read_text(encoding="utf-8")
    )
    for path in sorted((root / "apps/macos/Sources").rglob("*.swift"))
}


def until(source, start, ends):
    """The text from `start` to the first of `ends` outside brackets and strings."""
    depth, quoted, at = 0, False, start
    while at < len(source):
        letter = source[at]
        if quoted:
            at += letter == "\\"
            quoted = letter != '"'
        elif depth == 0 and letter in ends:
            break
        elif letter == '"':
            quoted = True
        else:
            depth += (letter in "([{") - (letter in ")]}")
        at += 1
    return source[start:at]


def body(name, is_call, source):
    """The body of the property or function `name`, from this file first."""
    opening = rf"func\s+{name}\s*\([^{{]*{{" if is_call else rf"var\s+{name}\s*:[^={{\n]*{{"
    # A value that the view gets has no body, and another view can have a
    # property of that name.
    if not is_call and re.search(rf"\blet\s+{name}\s*:", source):
        return ""
    for text in [source, *sources.values()]:
        if found := re.search(opening, text):
            return until(text, found.end(), "}")
    return ""


def keys(text):
    return [key for key in re.findall(r'"(\w+)"', text) if key in catalog]


def named(text, source):
    """The keys behind the names in `text`: a property or a function of
    the view or of the view model, or a value that the same file gives to
    a field, as `addProfile: localized("…")` for `content.addProfile`."""
    found = []
    for owner, name, is_call in re.findall(r"((?:\w+\.)*)\b([a-z]\w*)\b(\()?", text):
        if owner in ("", "self.", "viewModel."):
            found += keys(body(name, bool(is_call), source)) if name != "localized" else []
        else:
            for given in re.finditer(rf"\b{name}:\s*(?=[\w.]*localized\()", source):
                found += keys(until(source, given.end(), ",)"))
    return found


def title(text):
    """`text` in title case. A name such as macOS or vapor.json stays."""
    words, result = text.split(" "), []
    for at, word in enumerate(words):
        bare = [re.sub(r"[^\w-]", "", near).lower() for near in words[max(at - 1, 0) : at + 1]]
        if "%" in word or word[1:] != word[1:].lower() or re.search(r"\w\.\w", word):
            result.append(word)
        elif bare[-1] == "re-create":
            # "Re" is a prefix, and no word that takes a capital.
            result.append("Re-create")
        elif bare[-1] in LOWERCASE and 0 < at < len(words) - 1 and " ".join(bare) not in PHRASAL_VERBS:
            result.append(word.lower())
        else:
            result.append("-".join(part[:1].upper() + part[1:] for part in word.split("-")))
    return " ".join(result)


titles = {key: "assets/locales/en.json" for key in catalog if NOTIFICATION.match(key)}
controls = 0
for path, source in sources.items():
    calls = list(CONTROL.finditer(source))
    if path.name == "MenuContent.swift":
        calls += MENU_ITEM.finditer(source)
    for call in calls:
        text = until(source, call.end(), ",)")
        end = call.end() + len(until(source, call.end(), ")"))
        if call[0] == "Text(" and not re.match(r"\)\s*\.tag\(", source[end:]):
            continue
        # `Button(action: …)` and `Section(footer: …)` begin with no title.
        used = [] if re.match(r"\s*\w+:", text) else keys(text) + named(text, source)
        controls += len(used)
        line = source.count("\n", 0, call.start()) + 1
        for key in used:
            titles.setdefault(key, f"{path.relative_to(root).as_posix()}:{line}")

SENTENCE_END = re.compile(r'[.?!][”"’)]?\s|\n')
dotted = [
    key for key, text in catalog.items() if text.endswith(".") and not SENTENCE_END.search(text[:-1])
]

unended = [
    key
    for key, text in catalog.items()
    if SENTENCE_END.search(text) and not re.search(r'[.?!:…][”"’)]?$', text)
]

if not controls:
    sys.exit("[lint] scripts/titles.sh found no control in apps/macos/Sources: bring CONTROL up to date.")
wrong = {
    key: where
    for key, where in titles.items()
    if key not in VALUES and title(catalog[key]) != catalog[key]
}
for key, where in wrong.items():
    print(f'[lint] {where}: the title "{catalog[key]}" ({key}) must be "{title(catalog[key])}"')
for key in dotted:
    print(f'[lint] assets/locales/en.json: "{catalog[key]}" ({key}) is one sentence, so it has no "." at its end')
for key in unended:
    print(f'[lint] assets/locales/en.json: "{catalog[key]}" ({key}) has more than one sentence, so the last one ends with a sign too')
if dotted or unended:
    sys.exit("[lint] A text of one sentence has no full stop at its end in the app, and a longer one has it (AGENTS.md §8.7).")
if wrong:
    print("[lint] A title of the Mac app takes title case (AGENTS.md §8.7).")
    sys.exit("[lint] Is a short word a part of a new verb, as in \"Sign In\"? Add it to PHRASAL_VERBS in scripts/titles.sh.")
PY
