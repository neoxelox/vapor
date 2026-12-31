#!/usr/bin/env python3
"""What a user has in Vapor before an update, and whether an update kept it.

  update_state.py make [<files>]   profiles, synced files, a trash, open questions
  update_state.py burst            new files on both sides, more than an install takes
  update_state.py in-hand          prints how many transfers the daemon has in hand
  update_state.py settle           waits until the profiles that may work have nothing to do
  update_state.py look <name>      writes down what there is
  update_state.py compare <old> <new>  prints what an update lost, as JSON
  update_state.py use              answers a question and restores a file of the trash
  update_state.py record           kills the daemon in the middle of its work, and
                                   writes what it leaves into the folder `recorded`,
                                   for `core/daemon/tests/published/`

It acts through the installed CLI and the folders, and reads the databases.
It runs in a Tier VM guest only: on another Mac it would be a real install.
Every file and every name is made up.
"""
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time

HOME = os.path.expanduser("~")
VAPOR = "/usr/local/bin/vapor"
RUNTIME = HOME + "/.vapor"
OUT = os.path.dirname(os.path.abspath(__file__))
# id: the folder here, the folder that plays the cloud, the mode.
PROFILES = {
    "home": ("Vapor", "CloudDrive/Vapor", "two-way"),
    "camera": ("Camera", "CloudDrive/Camera", "push-only"),
    "inbox": ("Inbox", "CloudDrive/Inbox", "pull-only"),
    "away": ("Away", "CloudDrive/Away", "two-way"),
}
# The two that sync. `inbox` waits for its confirmation, and the folder of
# `away` is gone.
AT_WORK = ("home", "camera")
TAG = "sh.arn.vapor.op-id"
# The daemon moves 3.1 MB a second on fixed inputs, and an install reaches it
# within about 35 seconds.
LARGE_FILES, LARGE_BYTES = 24, 12_000_000
SMALL_FILES = 2000


# Each start of the daemon has a scan in hand, and what the scan compares.
TRANSFERS_IN_HAND = "SELECT 1 FROM queue_intents WHERE state = 'leased' AND kind IN ('upload', 'download')"
# A daemon that is killed leaves the files that it was writing, for a day.
UNFINISHED = ".vapor-tmp-"


def fail(text):
    sys.exit(f"update_state: {text}")


def vapor(*arguments, check=True, **environment):
    done = subprocess.run([VAPOR, *arguments], capture_output=True, text=True, env={**os.environ, **environment})
    if check and done.returncode != 0:
        fail(f"vapor {' '.join(arguments)}: {done.stdout}{done.stderr}")
    return done.stdout


def answer_of(*arguments):
    """The JSON of a command, or an empty object while the daemon is away."""
    try:
        return json.loads(vapor(*arguments, "--json", check=False))
    except ValueError:
        return {}


def wait(what, seconds, probe):
    end = time.time() + seconds
    while time.time() < end:
        found = probe()
        if found:
            return found
        time.sleep(0.3)
    fail(f"{seconds} s passed without {what}: {vapor('status', check=False)}")


def roots(profile):
    return [os.path.join(HOME, folder) for folder in PROFILES[profile][:2]]


def database(profile):
    return f"{RUNTIME}/state/profiles/{profile}/vapor.sqlite"


def rows(path, query):
    connection = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=10)
    connection.row_factory = sqlite3.Row
    try:
        return [dict(row) for row in connection.execute(query)]
    finally:
        connection.close()


def write(path, content):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as out:
        out.write(content if isinstance(content, bytes) else content.encode())


def questions():
    keep = ("id", "profileId", "kind", "path", "question", "options", "choice", "createdAtMs")
    return [{key: one.get(key) for key in keep} for one in answer_of("decisions", "list").get("decisions", [])]


def asks(kind):
    return [one for one in questions() if one["kind"] == kind]


def is_quiet():
    at_work = [one for one in answer_of("status").get("profiles", []) if one["id"] in AT_WORK]
    return len(at_work) == len(AT_WORK) and all(
        one["run"]["state"] == "running" and one.get("queued") == 0
        and (one.get("reconcile") or {}).get("state") == "idle" for one in at_work)


def settle(seconds=600):
    def stays_quiet():
        if any(one["profileId"] in AT_WORK for one in asks("one-way-mode")):
            fail("a mirror that the user confirmed asks for its confirmation again")
        if not is_quiet():
            return False
        time.sleep(4)
        return is_quiet()
    wait("the end of the sync", seconds, stays_quiet)


def note(number):
    return f"notes/{number % 40:02}/note-{number:05}.txt"


def text_of_note(number):
    return f"note {number}\n" * (1 + number % 50)


def make(small_files=SMALL_FILES):
    small_files = int(small_files)
    # Before the profiles: a mirror asks again when its source is empty at the
    # first look and the question did not say so.
    for number in range(3):
        write(f"{roots('camera')[0]}/picture-{number}.txt", f"picture {number}\n" * 40)
        write(f"{roots('inbox')[1]}/mail-{number}.txt", f"mail {number}\n")
    for profile, (_, _, mode) in PROFILES.items():
        for root in roots(profile):
            os.makedirs(root, exist_ok=True)
        vapor("profiles", "add", "--id", profile, "--name", profile.title(), "--provider", "filesystem",
              "--local", roots(profile)[0], "--cloud", roots(profile)[1], "--mode", mode)
    vapor("config", "set", "timelineLimit", "77")
    vapor("config", "set", "trash.retentionDays", "21")
    vapor("service", "install", VAPOR_THROTTLE_INPUTS="static")
    wait("an answer of the daemon", 60, lambda: answer_of("status"))
    for question in wait("the question of `camera`", 60, lambda: [
            one for one in asks("one-way-mode") if one["profileId"] == "camera"]):
        vapor("decisions", "resolve", str(question["id"]), "--choose", "enable", "--profile", "camera")
    here, there = roots("home")
    for number in range(small_files):
        write(f"{(here, there)[number % 2]}/{note(number)}", text_of_note(number))
    write(f"{here}/plan.txt", "first draft\n")
    write(f"{here}/drafts/secret.key", "a rule hides this file later\n")
    # A built-in rule that came after 1.0.0-alpha.2 hides this one. What
    # synced before stays on both sides, and only its index row can go.
    write(f"{here}/project/site-packages/tool.py", "print('a tool')\n")
    write(f"{roots('away')[0]}/letter.txt", "a letter\n")
    settle()
    # Into the trash of this device, and into the one of the cloud folder.
    for number in range(0, 10, 2):
        os.remove(f"{there}/{note(number)}")
        os.remove(f"{here}/{note(number + 1)}")
    wait("the end of the ten notes on both sides", 120, lambda: not any(
        os.path.exists(f"{root}/{note(number)}") for root in (here, there) for number in range(10)))
    write(f"{here}/.vaporignore", "drafts/\n")
    settle()
    # Four questions of `home` and `inbox`, and the one about the folder of `away`.
    vapor("pause")
    write(f"{here}/plan.txt", "changed on this Mac\n")
    write(f"{there}/plan.txt", "changed in the cloud folder\n")
    write(f"{here}/report", "a file here\n")
    write(f"{there}/report/page.txt", "a folder there\n")
    write(f"{here}/with\\backslash.txt", "no sync path\n")
    vapor("resume")
    vapor("reconcile")
    # A version after 1.0.0-alpha.2 asks about the folder of a name that cannot sync.
    kinds = (("conflict",), ("type-mismatch",), ("unsyncable-name", "folder-names"), ("one-way-mode",))
    wait("the four questions", 120, lambda: all(any(map(asks, either)) for either in kinds))
    wait("the letter in the cloud folder", 60, lambda: os.path.isfile(f"{roots('away')[1]}/letter.txt"))
    os.rename(roots("away")[0], HOME + "/Away moved")
    wait("the question about the missing folder", 180, lambda: asks("root-missing"))
    settle()


def burst():
    sides = roots("home")
    wrote = {}

    def add(number, path, content):
        write(f"{sides[number % 2]}/{path}", content)
        wrote[path] = hashlib.sha256(content).hexdigest()

    for number in range(SMALL_FILES):
        add(number, f"burst/{number % 60:02}/item-{number:05}.txt", f"item {number}\n".encode() * (1 + number % 90))
    for number in range(LARGE_FILES):
        add(number, f"large/film-{number:02}.bin", os.urandom(LARGE_BYTES))
    with open(f"{OUT}/burst.json", "w") as out:
        json.dump(wrote, out)
    wait("work in the queue", 120, lambda: (answer_of("status").get("queued") or 0) > SMALL_FILES // 4)


def in_hand():
    print(len(rows(database("home"), TRANSFERS_IN_HAND)))


def use():
    """What the user does after the update does what it says."""
    here, there = roots("home")
    question = asks("type-mismatch")[0]
    vapor("decisions", "resolve", str(question["id"]), "--choose", "prefer-cloud", "--profile", "home")
    wait("the folder that the answer keeps", 60, lambda: os.path.isfile(f"{here}/report/page.txt"))
    if not os.path.isfile(f"{there}/report/page.txt"):
        fail("the folder that the answer keeps left the cloud")
    entry = next(one for one in answer_of("trash", "list")["entries"]
                 if one["reason"] == "cloud-delete" and "/notes/" in one["originalPath"])
    vapor("trash", "restore", entry["id"])
    back = os.path.relpath(entry["originalPath"], here)
    wait(f"{back} on both sides", 60, lambda: all(os.path.isfile(f"{root}/{back}") for root in (here, there)))
    wanted = text_of_note(int(back.split("note-")[1].split(".")[0]))
    for root in (here, there):
        with open(f"{root}/{back}") as file:
            if file.read() != wanted:
                fail(f"{back} came back from the trash with other bytes")


def paths_in(root):
    return sorted(os.path.relpath(os.path.join(folder, name), root)
                  for folder, _, names in os.walk(root) for name in names)


def tags_in(root):
    """The operation id that the daemon wrote on each file."""
    listed = subprocess.run(["/usr/bin/xattr", "-r", "-p", TAG, root], capture_output=True, text=True).stdout
    lines = (line.rsplit(": ", 1) for line in listed.splitlines() if ": " in line)
    return {os.path.relpath(path, root): tag for path, tag in lines}


def files_in(root):
    tags, found = tags_in(root), {}
    for path in paths_in(root):
        if os.path.basename(path).startswith(UNFINISHED):
            continue
        full = os.path.join(root, path)
        with open(full, "rb") as file:
            digest = hashlib.sha256(file.read()).hexdigest()
        look = os.lstat(full)
        found[path] = {"number": look.st_ino, "hash": digest, "modified": look.st_mtime_ns,
                       "mode": look.st_mode, "tag": tags.get(path)}
    return found


def transfers():
    """How many files went to the other side of `home`, by the statistics."""
    path = f"{RUNTIME}/state/statistics.sqlite"
    if not os.path.exists(path):
        return 0
    history = rows(path, "SELECT counts FROM history WHERE profile = 'home' AND span = 3600")
    counts = [json.loads(row["counts"]) for row in history]
    return sum((count.get(side) or {}).get(kind, 0) for count in counts for side in "ud" for kind in "ac")


def look(name):
    found = {
        "version": vapor("--version").strip(),
        "settings": json.load(open(f"{RUNTIME}/vapor.json")),
        "questions": questions(),
        "trash": answer_of("trash", "list").get("entries", []),
        "transfers": transfers(),
        "last crash": answer_of("service", "status")["crashLoop"]["lastCrashAtMs"],
        "folders": {}, "index": {}, "next to the databases": {},
        "unfinished": sum(os.path.basename(path).startswith(UNFINISHED)
                          for profile in PROFILES for root in roots(profile) for path in paths_in(root)),
    }
    for profile in PROFILES:
        found["folders"][profile] = [files_in(root) for root in roots(profile)]
        found["index"][profile] = {
            row["path_text"]: [row["content_hash"], row["size_bytes"], row["last_op_id"]]
            for row in rows(database(profile), "SELECT path_text, content_hash, size_bytes, last_op_id FROM sync_index")}
        found["next to the databases"][profile] = sorted(
            name for name in os.listdir(os.path.dirname(database(profile))) if not name.endswith(("-wal", "-shm")))
    with open(f"{OUT}/{name}.json", "w") as out:
        json.dump(found, out, indent=1, sort_keys=True)


def compare(old_name, new_name):
    old, new = (json.load(open(f"{OUT}/{name}.json")) for name in (old_name, new_name))
    faults, notes = [], []

    def same(what, before, after):
        if before != after:
            faults.append(f"{what}: before {json.dumps(before)[:400]}, after {json.dumps(after)[:400]}")

    same("the settings", old["settings"], new["settings"])
    # 1.0.0-alpha.2 asked about each file whose name cannot sync. This build
    # asks one time about the folder, and that question takes the place of them.
    of_a_file = [one for one in old["questions"] if one["kind"] == "unsyncable-name"]
    came = [one for one in new["questions"] if of_a_file and one["kind"] == "folder-names"]
    same("the open questions", [one for one in old["questions"] if one not in of_a_file],
         [one for one in new["questions"] if one not in came])
    if of_a_file:
        same("the questions about a folder with a name that cannot sync",
             [["home", ["rename", "skip"], None, True]],
             [[one["profileId"], [option["key"] for option in one["options"]], one["choice"],
               "with\\backslash.txt" in one["question"]] for one in came])
    # The first start of the app of 1.0.0-alpha.2 can count a crash. The service
    # forgets a crash after a time, so only a later one is of the update.
    if new["last crash"] is not None:
        same("the last crash that the service counts", old["last crash"], new["last crash"])
    # A newer version can say more of an entry. What the older one said is still so.
    said = {"originalPath"}.union(*old["trash"])
    before, after = ([{key: entry.get(key) for key in said} for entry in side["trash"]] for side in (old, new))
    same("the entries that left the trash", [], [entry["originalPath"] for entry in before if entry not in after])
    same("new entries in the trash", [], [entry["originalPath"] for entry in after if entry not in before][:10])
    wrote = json.load(open(f"{OUT}/burst.json")) if os.path.exists(f"{OUT}/burst.json") else {}
    for profile in PROFILES:
        before, after = old["index"][profile], new["index"][profile]
        gone = [path for path in before if path not in after and "/site-packages/" not in path]
        same(f"{profile}: index rows that went", [], gone[:10])
        other = [path for path in before if path in after and before[path] != after[path]]
        same(f"{profile}: index rows of another sync", [], other[:10])
        coming = wrote if profile == "home" else {}
        # The index names each file by its path on this Mac.
        rows_to_come = {f"{roots(profile)[0]}/{path}" for path in coming}
        same(f"{profile}: index rows that nobody asked for", [],
             [path for path in after if path not in before and path not in rows_to_come][:10])
        same(f"{profile}: files of the sync with no index row", [], sorted(rows_to_come - after.keys())[:10])
        aside = [name for name in new["next to the databases"][profile]
                 if name not in old["next to the databases"][profile]]
        notes += [f"{profile}: {name} is new next to the database" for name in aside]
        same(f"{profile}: damaged databases", [], [name for name in aside if ".corrupt-" in name])
        for at, side in enumerate(("this Mac", "the cloud folder")):
            before, after = old["folders"][profile][at], new["folders"][profile][at]
            gone = [path for path in before if path not in after]
            same(f"{profile}, {side}: files that went", [], gone[:10])
            written = [path for path in before if path in after and before[path] != after[path]]
            same(f"{profile}, {side}: files that were written again", [], written[:10])
            others = [path for path in after if path not in before and path not in coming]
            same(f"{profile}, {side}: files that nobody wrote", [], others[:10])
            missing = [path for path, digest in coming.items() if after.get(path, {}).get("hash") != digest]
            same(f"{profile}, {side}: files of the sync that did not come whole", [], sorted(missing)[:10])
    sent = new["transfers"] - old["transfers"]
    # Each new file has one transfer. The counts of the last minute can be
    # lost with a daemon that is killed, and no count goes back.
    if not 0 <= sent <= len(wrote):
        faults.append(f"the statistics count {sent} transfers for {len(wrote)} new files")
    notes.append(f"{old['version']} to {new['version']}: {len(wrote)} new files, {sent} transfers in the statistics")
    if new.get("unfinished"):
        notes.append(f"{new['unfinished']} files that a killed daemon had not finished; it removes them after a day")
    ours = lambda files: {path: file["hash"] for path, file in files.items()
                          if not path.startswith((".vapor", "drafts/", "report")) and "\\" not in path}
    for profile in AT_WORK:
        here, there = map(ours, new["folders"][profile])
        same(f"{profile}: files that differ between the two sides", [],
             sorted(path for path in set(here) | set(there) if here.get(path) != there.get(path))[:10])
    print(json.dumps({"faults": faults, "notes": notes}))


def record():
    """The state of `make` with more settings, a removal that is not over, and
    work in hand, as the daemon leaves it when it is killed."""
    settings = {
        "language": "es", "useGitignore": "false", "useVaporignore": "true",
        "preIgnoreRules": '["*.old", "build/"]', "postIgnoreRules": '["!keep.old"]',
        "resourceLimits.cpuPercent": "40", "resourceLimits.concurrentTransfers": "3",
        "idleBoost.enabled": "true", "idleBoost.minIdleSeconds": "600",
        "trash.useSystem": "false", "userActivity": "never",
    }
    for key, value in settings.items():
        vapor("config", "set", key, value)
    vapor("profiles", "set", "camera", "--resource-limits-bandwidth-percent", "55")
    vapor("profiles", "add", "--id", "old", "--name", "Old", "--provider", "filesystem",
          "--local", f"{HOME}/Old", "--cloud", f"{HOME}/CloudDrive/Old")
    wait("the state of the new profile", 60, lambda: os.path.exists(database("old")))
    settle()
    # A removal that is not over: the state of the profile cannot go.
    subprocess.run(["/usr/bin/chflags", "uchg", database("old")], check=True)
    vapor("profiles", "remove", "old", "--yes", check=False)
    here, there = roots("home")
    for number in range(1, 5):
        write(f"{(here, there)[number == 4]}/film-{number}.bin", os.urandom(40_000_000))
    write(f"{here}/{note(11)}", "one more version\n")
    for number in range(1, 6):
        write(f"{here}/waits-{number}.txt", f"waits {number}\n")
    write(f"{here}/closed.txt", "x\n")
    os.chmod(f"{here}/closed.txt", 0)
    failed = "SELECT 1 FROM queue_intents WHERE state = 'pending' AND last_error IS NOT NULL"
    wait("a transfer that failed one time", 60, lambda: rows(database("home"), failed))
    subprocess.run(["/bin/launchctl", "bootout", f"gui/{os.getuid()}/sh.arn.vapor.supervisor"], check=True)
    pid = subprocess.run(["/usr/bin/pgrep", "-x", "vapord"], capture_output=True, text=True).stdout.split()
    os.kill(int(pid[0]), 9)
    time.sleep(1)
    subprocess.run(["/usr/bin/chflags", "nouchg", database("old")], check=True)
    os.chmod(f"{here}/closed.txt", 0o200)
    if not rows(database("home"), TRANSFERS_IN_HAND):
        fail("the daemon had nothing in hand when it was killed")

    folder = f"{OUT}/recorded"
    shutil.copytree(RUNTIME, f"{folder}/vapor-dir", ignore=lambda _, names: [
        name for name in names if name == "logs" or name.endswith((".sock", ".lock", "-shm"))])
    found = {}
    for profile in PROFILES:
        found[profile] = {}
        for side, root, name in zip(("local", "cloud"), roots(profile), PROFILES[profile]):
            files = {}
            for path in paths_in(root):
                full = os.path.join(root, path)
                look = os.lstat(full)
                file = {"modifiedAtMs": look.st_mtime_ns // 1_000_000}
                if look.st_size > 100_000:
                    file["bytes"] = look.st_size
                elif not os.access(full, os.R_OK):
                    file["cannotBeRead"] = True
                else:
                    with open(full, encoding="utf-8") as text:
                        file["text"] = text.read()
                tag = subprocess.run(["/usr/bin/xattr", "-p", TAG, full], capture_output=True, text=True)
                if tag.returncode == 0:
                    file["tag"] = tag.stdout.strip()
                files[path] = file
            found[profile][side] = {"folder": name, "files": files}
    with open(f"{folder}/folders.json", "w") as out:
        json.dump(found, out, indent=1, sort_keys=True)
        out.write("\n")


def main():
    is_a_guest = subprocess.run(["/usr/sbin/sysctl", "-n", "kern.hv_vmm_present"], capture_output=True, text=True)
    if is_a_guest.stdout.strip() != "1":
        fail("this Mac is not a virtual machine")
    commands = {"make": make, "burst": burst, "in-hand": in_hand, "settle": settle, "look": look,
                "compare": compare, "use": use, "record": record}
    commands[sys.argv[1]](*sys.argv[2:])


if __name__ == "__main__":
    main()
