#!/usr/bin/env python3
"""drive_twins: two devices that make the same new file or folder in
Google Drive at the same moment. Drive lets two objects in one folder
have one name, so both creates land. Vapor then keeps the object that
Drive made first, and the device that made the later one takes it out
again (`docs/architecture/data-flow.md`, the check after a Google Drive
create).

  drive_twins.py seed [--files N] [--folders M] [--large MIB]
  drive_twins.py recreate
  drive_twins.py same [--files N] [--folders M]
  <command that prints the sign-in> | drive_twins.py watch <cloud folder> [--timeout S]
  <command that prints the sign-in> | drive_twins.py before <cloud folder>
  <command that prints the sign-in> | drive_twins.py twin <cloud folder> [count]
  <command that prints the sign-in> | drive_twins.py measure [rounds]

The run with two devices, one command after the other:

1. `seed` writes a tree into the folder of profile `default` and waits
   until the folder of profile `second` holds it.
2. `drive_probe.py cloud trash <cloud folder>` puts the cloud root in
   the trash of the account. Both profiles then ask `root-missing`.
3. `recreate` answers `recreate` for both profiles in the same moment,
   so both devices fill the new folder at once.
4. `watch` reads the cloud folder every 10 seconds and prints how many
   names hold more than one object, until none does for three reads in
   a row. Then it prints what both devices say: their open questions,
   and whether the two local folders hold the same files.

`before` makes two objects of one name with other content, as a pair
that was in Drive before the rule for a name changed: both devices
sync the first one, then a second one appears that is older by its
time and has the higher id. The name stood for the lower id before,
and stands for the older object now. Both devices must take the
content of the older object, and both objects must stay in Drive.

`same` makes the race on purpose: Vapor is paused, one new tree is
written into both local folders, and Vapor resumes, so both devices
upload the same new files and folders at the same moment. `watch`
follows it as after `recreate`.

`twin` makes the later one of two on purpose, with the real API: the
device of profile `default` uploads a new file, and the moment its
object is in Drive, the script pauses Vapor, makes an object with the
same content and the tag of an upload under that name, dated one
second earlier, as a second device would, and resumes. That device must put its own object in the
trash, and both devices must end with the object of the script. The
script makes the second object only while the state database still
holds the record of the check: a check that ran before saw the
device's object alone, which is no race, and the script makes another
pair in its place.

`measure` asks Drive what the check goes by, one line of JSON for each
figure: which time a new object gets (`created`: for one request, for a
session whose bytes go later, and for a body that is sent slowly),
whether a read of a name shows an object the moment its create is
answered (`listed`), whether the device of the later one of two
objects sees the first one at its first read (`pair`), what one
request that puts an object in the trash and marks it answers
(`trash`), and what a listing says of the children of a folder in the
trash (`trash.folder`).

`<cloud folder>` starts at the top of the Drive. The sign-in is the
JSON document that `sign_in.py probe` prints. Only for the dedicated
test account, and only inside a guest.
"""
import argparse
import json
import os
import sys
import threading
import time
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to start outside a guest)
import drive_probe as probe  # noqa: E402
from drive_tests import A, B, r, tree, w, wait_equal  # noqa: E402

API, UPLOAD, FOLDER = probe.API, probe.UPLOAD, probe.FOLDER
FIELDS = "id,name,mimeType,size,md5Checksum,appProperties,parents,trashed,modifiedTime,createdTime"
PROFILES = ("default", "second")
SUB = "t-twins"


def stamp_ms(text):
    return probe.stamp_ms({"modifiedTime": text})


def children(folder_id):
    """Every object in a folder that is not in the trash."""
    found, token = [], None
    while True:
        q = urllib.parse.quote(f"'{folder_id}' in parents and trashed = false")
        url = f"{API}/files?q={q}&fields=nextPageToken,files({FIELDS})&pageSize=1000"
        if token:
            url += "&pageToken=" + urllib.parse.quote(token)
        page = probe.js("GET", url)
        found += page.get("files", [])
        token = page.get("nextPageToken")
        if not token:
            return found


def named(folder_id, name):
    """The provider's read of one name in one folder."""
    escaped = name.replace("\\", "\\\\").replace("'", "\\'")
    q = urllib.parse.quote(f"'{folder_id}' in parents and name = '{escaped}' and trashed = false")
    files = probe.js("GET", f"{API}/files?q={q}&fields=nextPageToken,files({FIELDS})&pageSize=100").get("files", [])
    return [f for f in files if f["name"] == name]


# ---------------------------------------------------------------------
# The run with two devices
# ---------------------------------------------------------------------

def seed(files, folders, large_mib):
    names = []
    for folder in range(folders):
        for index in range(files):
            rel = f"{SUB}/dir{folder:02d}/sub/note_{index:03d}.md"
            w(os.path.join(A, rel), f"# note {folder}/{index}\n" + "text\n" * 40)
            names.append(rel)
    for index in range(files):
        rel = f"{SUB}/top_{index:03d}.txt"
        w(os.path.join(A, rel), f"top {index}\n")
        names.append(rel)
    if large_mib:
        rel = f"{SUB}/large.bin"
        w(os.path.join(A, rel), os.urandom(1 << 20) * large_mib)
        names.append(rel)
    started = time.time()
    took = wait_equal(SUB, 1800)
    print(json.dumps({"seed": len(names), "folders": folders * 2 + 1, "on_both_devices_after_s": took and round(took), "waited_s": round(time.time() - started)}), flush=True)
    sys.exit(0 if took is not None else 1)


def same(files, folders):
    sub = f"t-same-{int(time.time())}"
    vt.vapor("pause")
    names = []
    for folder in range(folders):
        for index in range(files):
            names.append(f"{sub}/dir{folder:02d}/note_{index:03d}.md")
    names += [f"{sub}/top_{index:03d}.txt" for index in range(files)]
    for rel in names:
        data = f"# {rel}\n" + "text\n" * 40
        w(os.path.join(A, rel), data)
        w(os.path.join(B, rel), data)
    # Both devices see the tree before they send anything.
    time.sleep(5)
    vt.vapor("resume")
    print(json.dumps({"same": sub, "files": len(names), "folders": folders + 1, "resumed_at_ms": int(time.time() * 1000)}), flush=True)


def decisions(profile):
    """The open questions of one profile. The command lists every
    profile, and each question names its own."""
    listed = vt.vapor_json("decisions", "list")
    if listed is None:
        return None
    return [d for d in listed.get("decisions", []) if d.get("profileId") == profile]


def recreate():
    """Waits until both profiles ask about the cloud root, then answers
    both in the same moment."""
    deadline = time.time() + 300
    asked = {}
    while time.time() < deadline and len(asked) < len(PROFILES):
        for profile in PROFILES:
            for decision in decisions(profile) or []:
                if decision.get("kind") == "root-missing":
                    asked[profile] = decision["id"]
        time.sleep(1)
    if len(asked) < len(PROFILES):
        sys.exit(f"drive_twins: not every profile asked about the cloud root: {asked}")
    go = threading.Barrier(len(PROFILES))
    answers = {}

    def answer(profile):
        go.wait()
        answers[profile] = vt.vapor("decisions", "resolve", str(asked[profile]), "--choose", "recreate", "--profile", profile)[0]

    threads = [threading.Thread(target=answer, args=(profile,)) for profile in PROFILES]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    print(json.dumps({"recreate": answers, "at_ms": int(time.time() * 1000)}), flush=True)
    sys.exit(0 if all(code == 0 for code in answers.values()) else 1)


def count(root_id):
    """Walks the cloud folder. Returns (objects, the names that hold
    more than one object, each as its path)."""
    objects, twice, queue = 0, [], [(root_id, "")]
    while queue:
        folder_id, path = queue.pop()
        by_name = {}
        for child in children(folder_id):
            objects += 1
            by_name.setdefault(child["name"], []).append(child)
        for name, held in by_name.items():
            here = f"{path}/{name}" if path else name
            if len(held) > 1:
                twice.append({"path": here, "objects": len(held), "folders": sum(1 for h in held if h["mimeType"] == FOLDER),
                              "one_content": len({h.get("md5Checksum") for h in held}) == 1})
            for one in held:
                if one["mimeType"] == FOLDER:
                    queue.append((one["id"], here))
    return objects, twice


def watch(path, timeout):
    """Reads the cloud folder every 10 seconds until, for three reads in
    a row, no name holds two objects and the number of objects stays
    the same: a folder that both devices still fill can be clean for a
    moment."""
    started, clean, last = time.time(), 0, None
    most = 0
    while time.time() - started < timeout:
        root = probe.find(path)
        objects, twice = count(root["id"])
        most = max(most, len(twice))
        print(json.dumps({"after_s": round(time.time() - started), "objects": objects, "names_twice": len(twice),
                          "folders_twice": sum(1 for t in twice if t["folders"]), "sample": twice[:5]}), flush=True)
        clean = clean + 1 if not twice and objects == last else 0
        last = objects
        if clean >= 3:
            break
        time.sleep(10)
    questions = {profile: [(d.get("kind"), d.get("path")) for d in decisions(profile) or []] for profile in PROFILES}
    local_a, local_b = tree(A), tree(B)
    verdict = {
        "names_twice_at_the_end": len(twice),
        "most_names_twice_seen": most,
        "open_questions": questions,
        "local_folders_equal": local_a == local_b,
        "files_on_each_device": [len(local_a), len(local_b)],
        "after_s": round(time.time() - started),
    }
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    sys.exit(0 if not twice and local_a == local_b and not any(questions.values()) else 1)


def create_dated(parent, name, content, created, properties=None):
    """A create that sets the time of the object itself, as another
    program can. `properties` are the app properties of the object."""
    metadata = {"name": name, "parents": [parent], "createdTime": created}
    if properties:
        metadata["appProperties"] = properties
    headers, body = probe.multipart(metadata, content)
    status, _, raw = probe.call("POST", f"{UPLOAD}/files?uploadType=multipart&fields={FIELDS}", headers, body)
    if status >= 300:
        raise RuntimeError(f"create answered {status}: {raw[:300]!r}")
    return json.loads(raw)


def on_both_devices(name, content, timeout):
    started = time.time()
    while time.time() - started < timeout:
        if r(os.path.join(A, name)) == content and r(os.path.join(B, name)) == content:
            return round(time.time() - started)
        time.sleep(1)
    return None


def before(path):
    root = probe.find(path)
    name = f"before-{int(time.time())}.txt"
    newer_bytes, older_bytes = b"the newer bytes\n", b"the older bytes\n"
    newer, _, _ = create_timed(root["id"], name, newer_bytes)
    took = on_both_devices(name, newer_bytes, 600)
    if took is None:
        sys.exit("drive_twins: the first object did not reach both devices")
    # The second object: a day older by its time, and with the higher
    # id. Drive gives the ids, so a create with a lower id goes to the
    # trash and is made again.
    created = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 86400))
    older, tries = None, 0
    while older is None:
        tries += 1
        made = create_dated(root["id"], name, older_bytes, created)
        if made["id"] > newer["id"]:
            older = made
        else:
            probe.js("PATCH", f"{API}/files/{made['id']}?fields=id,trashed", {"trashed": True})
            if tries >= 12:
                sys.exit("drive_twins: no create got an id above the first object's")
    flipped = on_both_devices(name, older_bytes, 900)
    in_drive = named(root["id"], name)
    verdict = {
        "first_object_on_both_devices_after_s": took,
        "time_of_the_second_object_as_set": older.get("createdTime", "").startswith(created[:19]),
        "second_object_has_the_higher_id": older["id"] > newer["id"],
        "creates_until_the_higher_id": tries,
        "both_devices_took_the_older_content_after_s": flipped,
        "objects_under_the_name_in_drive": len(in_drive),
        "one_of_them_is_the_first_object": any(f["id"] == newer["id"] for f in in_drive),
        "open_questions": {profile: [(d.get("kind"), d.get("path")) for d in decisions(profile) or []] for profile in PROFILES},
    }
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    sys.exit(0 if flipped is not None and len(in_drive) == 2 else 1)


# The records of the checks that the device of profile `default` owes.
OWED = "SELECT value FROM state_entries WHERE key >= 'provider.follow_up.' AND key < 'provider.follow_up/'"
# The profile `default` that `vapor init` makes keeps its records in
# the database of the runtime directory, not under `profiles/`.
DB_DEFAULT = vt.VDIR + "/state/vapor.sqlite"


def owed(folder_id, name):
    """Whether the device of profile `default` still owes the check of
    its create of `name` in `folder_id`. Each tick saves the records,
    also while the profile is paused."""
    tags = (f'"parentId":"{folder_id}"', f'"name":"{name}"')
    return any(all(tag in (value or "") for tag in tags) for (value,) in vt.db_rows(OWED, db=DB_DEFAULT))


def twin(path, count):
    # A database that cannot be read would count every pair as checked
    # first, and the run would make no twin.
    if not os.path.exists(DB_DEFAULT):
        sys.exit(f"twin: no state database of the profile default at {DB_DEFAULT}")
    sub = f"t-twin-{int(time.time())}"
    root = probe.find(path)
    folder_id, made, missed, checked_first = None, {}, [], []
    index = 0
    while len(made) < count and index < 3 * count:
        name = f"twin_{index:02d}.txt"
        index += 1
        content = f"{sub}/{name}\n".encode() * 20
        w(os.path.join(A, sub, name), content)
        deadline = time.time() + 120
        own = None
        while time.time() < deadline and own is None:
            if folder_id is None:
                found = named(root["id"], sub)
                folder_id = found[0]["id"] if found else None
            if folder_id is not None:
                objects = named(folder_id, name)
                own = objects[0] if objects else None
            if own is None:
                time.sleep(0.2)
        if own is None:
            missed.append(name)
            continue
        # A paused profile starts no poll, so its check waits. A poll
        # that was on its way can still make the check, with the own
        # object alone; it ends, and a tick saves its records, well
        # inside this wait.
        vt.vapor("pause")
        time.sleep(10)
        if not owed(folder_id, name):
            # The check ran before a second object existed: the device
            # saw its object alone, and rightly kept it. No race.
            checked_first.append(name)
            vt.vapor("resume")
            continue
        earlier = stamp_ms(own["createdTime"]) - 1000
        created = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(earlier / 1000)) + f".{earlier % 1000:03d}Z"
        # The tag that an upload of a second device puts on its object.
        tag = {"vaporOpId": f"twin-script-{name}"}
        made[name] = (own["id"], create_dated(folder_id, name, content, created, tag)["id"], content)
        vt.vapor("resume")
    # Until every check ended, then a moment for the downloads.
    deadline = time.time() + 600
    while time.time() < deadline and any(owed(folder_id, name) for name in made):
        time.sleep(2)
    still_owed = [name for name in made if owed(folder_id, name)]
    time.sleep(30)
    left, kept, devices = [], 0, 0
    for name, (own_id, other_id, content) in made.items():
        ids = [f["id"] for f in named(folder_id, name)]
        if ids == [other_id]:
            kept += 1
        else:
            left.append({"name": name, "objects": len(ids), "own_still_there": own_id in ids})
        if r(os.path.join(A, sub, name)) == content and r(os.path.join(B, sub, name)) == content:
            devices += 1
    verdict = {"twins_made": len(made), "own_object_in_the_trash_and_the_other_kept": kept,
               "on_both_devices_with_that_content": devices, "not_settled": left, "never_seen": missed,
               "checked_before_a_second_object_existed": checked_first, "checks_still_owed": still_owed,
               "open_questions": {profile: [(d.get("kind"), d.get("path")) for d in decisions(profile) or []] for profile in PROFILES}}
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    sys.exit(0 if kept == len(made) == count and devices == count else 1)


# ---------------------------------------------------------------------
# What Drive does
# ---------------------------------------------------------------------

def create_timed(parent, name, content):
    """One multipart create. Returns (object, answer time of Drive in
    ms, answer time of this guest in ms)."""
    headers, body = probe.multipart({"name": name, "parents": [parent]}, content)
    status, answer, raw = probe.call("POST", f"{UPLOAD}/files?uploadType=multipart&fields={FIELDS}", headers, body)
    if status >= 300:
        raise RuntimeError(f"create answered {status}: {raw[:300]!r}")
    date = probe.http_date_ms(answer.get("Date") or answer.get("date"))
    return json.loads(raw), date, int(time.time() * 1000)


def m_created(root, rounds):
    # One request: the time of the object against the time of the answer.
    before_answer = []
    for index in range(rounds):
        made, date, _ = create_timed(root, f"one-request-{index}.txt", b"content\n")
        before_answer.append(date - stamp_ms(made["createdTime"]))
    probe.out("created.one_request", rounds=rounds, answer_date_minus_created_ms=before_answer,
              note="the Date header has whole seconds")

    # A session that opens, waits, and then sends its bytes: which of
    # the two moments is the time of the object.
    content = os.urandom(6 << 20)
    status, headers, raw = probe.call("POST", f"{UPLOAD}/files?uploadType=resumable&fields={FIELDS}",
                                      {"Content-Type": "application/json", "X-Upload-Content-Length": str(len(content))},
                                      json.dumps({"name": "session.bin", "parents": [root]}).encode())
    if status >= 300:
        raise RuntimeError(f"the session did not open ({status}): {raw[:300]!r}")
    opened = probe.http_date_ms(headers.get("Date") or headers.get("date"))
    session = headers.get("Location") or headers.get("location")
    time.sleep(30)
    status, headers, raw = probe.call("PUT", session, {"Content-Range": f"bytes 0-{len(content) - 1}/{len(content)}"}, content)
    if status not in (200, 201):
        raise RuntimeError(f"the bytes answered {status}: {raw[:300]!r}")
    made = json.loads(raw)
    landed = probe.http_date_ms(headers.get("Date") or headers.get("date"))
    created = stamp_ms(made["createdTime"])
    probe.out("created.session", waited_s=30, created_minus_session_opened_ms=created - opened,
              answer_minus_created_ms=landed - created,
              the_time_is_of="the commit" if abs(landed - created) < abs(created - opened) else "the session")

    # A body that is sent slowly: the first byte, the last byte, or the
    # answer.
    headers, body = probe.multipart({"name": "slow.bin", "parents": [root]}, os.urandom(1 << 20))
    path = f"/upload/drive/v3/files?uploadType=multipart&fields={FIELDS}"
    status, _, raw, first, last, answered = probe.slow_request("POST", path, headers, body, 20)
    if status >= 300:
        raise RuntimeError(f"the slow create answered {status}: {raw[:300]!r}")
    created = stamp_ms(json.loads(raw)["createdTime"])
    first_ms, last_ms = int(first * 1000), int(last * 1000)
    probe.out("created.slow_body", body_s=20, created_minus_first_byte_ms=created - first_ms,
              created_minus_last_byte_ms=created - last_ms, answer_minus_created_ms=int(answered * 1000) - created,
              the_time_is_of="the end of the request" if abs(created - last_ms) < abs(created - first_ms) else "the start of the request",
              note="the first two are against the clock of this guest")


def m_listed(root, rounds):
    """Is an object in a read of its name, and in a listing of its
    folder, the moment the answer of its create is back."""
    by_name, by_folder, read_ms = 0, 0, []
    for index in range(rounds):
        made, _, _ = create_timed(root, f"listed-{index}.txt", b"content\n")
        started = time.time()
        if any(f["id"] == made["id"] for f in named(root, made["name"])):
            by_name += 1
        read_ms.append(int((time.time() - started) * 1000))
        if any(f["id"] == made["id"] for f in children(root)):
            by_folder += 1
    probe.out("listed", rounds=rounds, in_the_read_of_its_name=by_name, in_the_listing_of_its_folder=by_folder,
              read_ms_min=min(read_ms), read_ms_max=max(read_ms))


def m_pair(root, rounds):
    """Two creates of one name in the same moment. The object with the
    later time belongs to the device that must act: does its first read
    show the object that Drive made first?"""
    seen_at_once, seen_after_3s, same_time, apart_ms = 0, 0, 0, []
    for index in range(rounds):
        name = f"pair-{index}.txt"
        go = threading.Barrier(2)
        made = [None, None]
        first_read = [None, None]

        def device(slot):
            go.wait()
            made[slot], _, _ = create_timed(root, name, b"same content\n")
            first_read[slot] = [f["id"] for f in named(root, name)]

        threads = [threading.Thread(target=device, args=(slot,)) for slot in (0, 1)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        times = [stamp_ms(m["createdTime"]) for m in made]
        apart_ms.append(abs(times[0] - times[1]))
        if times[0] == times[1]:
            same_time += 1
        order = sorted((0, 1), key=lambda slot: (times[slot], made[slot]["id"]))
        first, later = order
        if made[first]["id"] in first_read[later]:
            seen_at_once += 1
        time.sleep(3)
        if made[first]["id"] in [f["id"] for f in named(root, name)]:
            seen_after_3s += 1
    probe.out("pair", rounds=rounds, later_device_saw_the_first_object_at_its_first_read=seen_at_once,
              and_3s_after_its_answer=seen_after_3s, both_with_one_time=same_time,
              created_apart_ms_min=min(apart_ms), created_apart_ms_max=max(apart_ms))


def m_trash(root):
    """What the removal and its undo rest on: one request puts an
    object in the trash and writes a property, its answer holds the
    object as it went, the time of the object stays, and a property set
    to null is gone."""
    made, _, _ = create_timed(root, "trash.txt", b"content\n")
    gone = probe.js("PATCH", f"{API}/files/{made['id']}?fields={FIELDS}", {"trashed": True, "appProperties": {"vaporTwin": "other-id"}})
    back = probe.js("PATCH", f"{API}/files/{made['id']}?fields={FIELDS}", {"trashed": False, "appProperties": {"vaporTwin": None}})
    probe.out("trash", in_the_trash=gone.get("trashed"), answer_holds_the_content=gone.get("md5Checksum") == made.get("md5Checksum"),
              property_written=(gone.get("appProperties") or {}).get("vaporTwin") == "other-id",
              time_unchanged=gone.get("createdTime") == made.get("createdTime") == back.get("createdTime"),
              back_out=back.get("trashed") is False, property_gone="vaporTwin" not in (back.get("appProperties") or {}))


def m_trash_folder(root):
    """What Drive says of the children of a folder in the trash: one
    that was in it, and one that comes in after. The merge of two
    folders lists a folder after it went to the trash, to see a child
    that came in between."""
    folder = probe.js("POST", f"{API}/files?fields=id", {"name": "goes-to-the-trash", "mimeType": FOLDER, "parents": [root]})
    create_timed(folder["id"], "was-in-it.txt", b"content\n")
    probe.js("PATCH", f"{API}/files/{folder['id']}?fields=id,trashed", {"trashed": True})
    create_timed(folder["id"], "came-in-after.txt", b"content\n")
    with_filter = sorted(f["name"] for f in children(folder["id"]))
    q = urllib.parse.quote(f"'{folder['id']}' in parents")
    every = probe.js("GET", f"{API}/files?q={q}&fields=files(id,name,trashed,explicitlyTrashed)&pageSize=1000").get("files", [])
    probe.out("trash.folder", listed_with_trashed_false=with_filter,
              listed_with_no_filter={f["name"]: {"trashed": f.get("trashed"), "explicitlyTrashed": f.get("explicitlyTrashed")} for f in every})


def measure(rounds):
    root = probe.js("POST", f"{API}/files?fields=id,name", {"name": f"VaporProbe-twins-{int(time.time())}", "mimeType": FOLDER, "parents": ["root"]})
    print(f"probe folder: {root['name']}", flush=True)
    try:
        m_created(root["id"], rounds)
        m_listed(root["id"], rounds)
        m_pair(root["id"], rounds)
        m_trash(root["id"])
        m_trash_folder(root["id"])
    finally:
        probe.js("PATCH", f"{API}/files/{root['id']}?fields=id,trashed", {"trashed": True})
        print("the probe folder is in the trash of the account", flush=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="command", required=True)
    s = sub.add_parser("seed")
    s.add_argument("--files", type=int, default=20, help="files in each folder, and at the top")
    s.add_argument("--folders", type=int, default=5)
    s.add_argument("--large", type=int, default=0, help="one file of this many MiB, which goes up in chunks above 5")
    sub.add_parser("recreate")
    sa = sub.add_parser("same")
    sa.add_argument("--files", type=int, default=20, help="files in each folder, and at the top")
    sa.add_argument("--folders", type=int, default=5)
    wa = sub.add_parser("watch")
    wa.add_argument("path")
    wa.add_argument("--timeout", type=int, default=1800)
    be = sub.add_parser("before")
    be.add_argument("path")
    tw = sub.add_parser("twin")
    tw.add_argument("path")
    tw.add_argument("count", type=int, nargs="?", default=10)
    me = sub.add_parser("measure")
    me.add_argument("rounds", type=int, nargs="?", default=10)
    a = ap.parse_args()
    if a.command == "seed":
        seed(a.files, a.folders, a.large)
    if a.command == "recreate":
        recreate()
    if a.command == "same":
        same(a.files, a.folders)
        return
    # The ones that talk to Drive read the sign-in on stdin.
    probe.refresh(json.loads(sys.stdin.read()))
    if a.command == "watch":
        watch(a.path, a.timeout)
    if a.command == "before":
        before(a.path)
    if a.command == "twin":
        twin(a.path, a.count)
    measure(a.rounds)


if __name__ == "__main__":
    main()
