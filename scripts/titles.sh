#!/usr/bin/env bash
set -euo pipefail

# Checks that the titles of the Mac app are in title case (AGENTS.md
# §8.7): each button, menu item, pop-up item, tab, window, section, and
# notification. It reads which catalog keys are titles from the Swift
# sources, so there is no list of keys to keep. It does not see a label
# or a sentence in title case, the title of a sheet, a kind of control
# that CONTROL below does not name, or a text that the catalog does not
# hold.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

PYTHONUTF8=1 python3 - "$ROOT_DIR" <<'PY'
import json
import re
import sys
from pathlib import Path

# A short word takes a capital only as a part of a verb: "Sign In to
# Google Drive", but "Show in Finder". A new verb of this kind goes here.
PHRASAL_VERBS = {"set up", "sign in", "sign out", "start up", "turn off", "turn on"}
LOWERCASE = set(
    "a an the and but or nor for yet so as to at by from in into of off on onto out over up with".split()
)

# What stands before the text of a control.
CONTROL = re.compile(
    r"\bButton\(|\baddButton\(withTitle:|\bbutton:\s*(?=\")|\bNSMenuItem\(title:"
    r"|\.tabItem\s*\{\s*Label\(|\bText\((?=[^\n]*\)\s*\.tag\()"
    r"|\bWindow\(|\.navigationTitle\(|\bSection\("
)
MENU_ITEM = re.compile(r"\btitle:\s*(?=\w+\()|\bsyncItem\(")
NOTIFICATION = re.compile(r"notification_\w*title")

root = Path(sys.argv[1])
catalog = json.loads((root / "assets/locales/en.json").read_text(encoding="utf-8"))
sources = {
    path: path.read_text(encoding="utf-8")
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
    for text in [source, *sources.values()]:
        if found := re.search(opening, text):
            return until(text, found.end(), "}")
    return ""


def keys(text):
    return [key for key in re.findall(r'"(\w+)"', text) if key in catalog]


def title(text):
    """`text` in title case. A name such as macOS or vapor.json stays."""
    words, result = text.split(" "), []
    for at, word in enumerate(words):
        bare = [re.sub(r"[^\w-]", "", near).lower() for near in words[max(at - 1, 0) : at + 1]]
        if "%" in word or word[1:] != word[1:].lower() or re.search(r"\w\.\w", word):
            result.append(word)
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
        used = keys(text)
        for name, is_call in [] if used else re.findall(r"\b([a-z]\w*)\b(\()?", text):
            if name != "localized":
                used += keys(body(name, bool(is_call), source))
        controls += len(used)
        line = source.count("\n", 0, call.start()) + 1
        for key in used:
            titles.setdefault(key, f"{path.relative_to(root).as_posix()}:{line}")

if not controls:
    sys.exit("[lint] scripts/titles.sh found no control in apps/macos/Sources: bring CONTROL up to date.")
wrong = {key: where for key, where in titles.items() if title(catalog[key]) != catalog[key]}
for key, where in wrong.items():
    print(f'[lint] {where}: the title "{catalog[key]}" ({key}) must be "{title(catalog[key])}"')
if wrong:
    print("[lint] A title of the Mac app takes title case (AGENTS.md §8.7).")
    sys.exit("[lint] Is a short word a part of a new verb, as in \"Sign In\"? Add it to PHRASAL_VERBS in scripts/titles.sh.")
PY
