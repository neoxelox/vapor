#!/usr/bin/env python3
"""drive_deletions: the end of a compared deletion in Google Drive,
when the deletion itself did not end it.

  <command that prints the sign-in> | drive_deletions.py run <path of the cloud folder> [--only CASE]

A deletion that compares takes the object out of its name first, into
the trash of Drive, and leaves a record with the engine until the
comparison ends. A lost answer, a way back that fails, or a stop in
between leaves the record, and a changes poll of the next daemon ends
it. Each case makes that state with the installed daemon: it syncs a
file to both folders of the guest (profiles `default` and `second`),
stops the daemon, deletes the file in the folder of `default`, puts
the object in the trash of Drive as the request of the deletion does,
and stores the record that the deletion leaves in the state database
of `default`. Before the request, another device acted:

- `back`: it wrote the file. The version comes back under its name.
- `copy`: it wrote the file, and made a new file under the name after
  the request. The version comes back as a `~conflict-replaced-<ms>`
  copy next to it, out of the trash and renamed in one request.
- `seen`: nothing. The object stays in the trash.
- `gone`: it wrote the file, and the object left the trash for good.
  Nothing comes back, and the log has one WARNING for it.
- `folder`: the file is in a folder `box`, which the user deleted on
  the device. Another device wrote the file before the request, and
  the deletion of the folder then sent `box` to the trash. The version
  comes back in a new folder `box`, out of the trash and moved in one
  request, and reaches both folders.

The script then starts the daemon and waits until the record ended
and both folders and the cloud hold what the case expects. It reads
the sign-in on stdin.
"""
import argparse
import calendar
import hashlib
import json
import os
import shutil
import sqlite3
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to start outside a guest)
import drive_probe as probe  # noqa: E402
from drive_tests import A, B, r, w, wait_equal  # noqa: E402
from drive_twins import DB_DEFAULT, OWED, children, named  # noqa: E402

API = probe.API
CASES = ("back", "copy", "seen", "gone", "folder")
# The prefix of the keys of the follow-up records in the state database.
FOLLOW_UP = "provider.follow_up."


def out(**what):
    print(json.dumps(what, ensure_ascii=False), flush=True)


def look(file_id):
    status, _, raw = probe.call("GET", f"{API}/files/{file_id}?fields=id,name,trashed,explicitlyTrashed,md5Checksum,modifiedTime")
    return json.loads(raw) if status < 300 else {"status": status}


def stop_the_daemon():
    vt.vapor("service", "stop", timeout=120)
    deadline = time.time() + 60
    while vt.daemon_pid() is not None and time.time() < deadline:
        time.sleep(0.5)
    return vt.daemon_pid() is None


def start_the_daemon():
    vt.vapor("service", "start", timeout=120)
    deadline = time.time() + 120
    while vt.daemon_pid() is None and time.time() < deadline:
        time.sleep(0.5)
    return vt.daemon_pid() is not None


def store_the_record(record):
    """Stores `record` as the engine stores a follow-up record: the key
    is the prefix and the first 16 bytes of its SHA-256, in hex."""
    key = FOLLOW_UP + hashlib.sha256(record.encode()).hexdigest()[:32]
    con = sqlite3.connect(DB_DEFAULT, timeout=10)
    try:
        with con:
            con.execute(
                "INSERT OR REPLACE INTO state_entries (key, value, updated_at_ms) VALUES (?, ?, ?)",
                (key, record, int(time.time() * 1000)),
            )
    finally:
        con.close()


def deletion_records():
    found = []
    for (value,) in vt.db_rows(OWED, db=DB_DEFAULT):
        try:
            record = json.loads(value or "")
        except ValueError:
            continue
        if isinstance(record, dict) and "deletionCheck" in record:
            found.append(record["deletionCheck"])
    return found


def copy_name(name, at_ms):
    stem, ext = os.path.splitext(name)
    return f"{stem}~conflict-replaced-{at_ms}{ext}"


def ms_of(rfc3339):
    whole, _, rest = rfc3339.partition(".")
    millis = int((rest.rstrip("Z") + "000")[:3]) if rest else 0
    return calendar.timegm(time.strptime(whole, "%Y-%m-%dT%H:%M:%S")) * 1000 + millis


def the_record(root_id, file_id, path, content):
    return json.dumps({"deletionCheck": {
        "rootId": root_id,
        "id": file_id,
        "path": path,
        "folder": False,
        "size": len(content),
        "md5": probe.md5(content),
        "notedAtMs": int(time.time() * 1000),
    }}, separators=(",", ":"))


def folder_case(sub, root_id, folder_id, timeout):
    name = "folder.txt"
    base = f"{sub}/box/{name}: the version that both devices synced\n".encode()
    theirs = f"{sub}/box/{name}: a save of another device before the deletion landed\n".encode()
    report = {"case": "folder", "file": f"box/{name}"}

    def done(**what):
        report.update(what)
        out(**report)
        return report

    w(os.path.join(A, sub, "box", name), base)
    if wait_equal(sub, 600) is None or r(os.path.join(B, sub, "box", name)) != base:
        return done(passed=False, why="the file did not reach the other folder")
    boxes = named(folder_id, "box")
    objects = named(boxes[0]["id"], name) if len(boxes) == 1 else []
    if len(objects) != 1 or objects[0].get("md5Checksum") != probe.md5(base):
        return done(passed=False, why="the cloud does not hold one object with the synced version")
    box_id, file_id = boxes[0]["id"], objects[0]["id"]

    if not stop_the_daemon():
        return done(passed=False, why="the daemon did not stop")
    shutil.rmtree(os.path.join(A, sub, "box"))
    probe.overwrite(file_id, theirs)
    probe.js("PATCH", f"{API}/files/{file_id}?fields=id", {"trashed": True})
    # The deletion of the folder found no entry that a listing shows.
    probe.js("PATCH", f"{API}/files/{box_id}?fields=id", {"trashed": True})
    store_the_record(the_record(root_id, file_id, f"{sub}/box/{name}", base))
    if not start_the_daemon():
        return done(passed=False, why="the daemon did not start")

    began, deadline = time.time(), time.time() + timeout
    ended = cloud_ok = devices_ok = False
    while time.time() < deadline:
        ended = not any(d.get("id") == file_id for d in deletion_records())
        live = named(folder_id, "box")
        inside = children(live[0]["id"]) if len(live) == 1 else []
        cloud_ok = (len(live) == 1 and live[0]["id"] != box_id
                    and [(f["id"], f["name"], f.get("md5Checksum")) for f in inside] == [(file_id, name, probe.md5(theirs))])
        devices_ok = all(r(os.path.join(root, sub, "box", name)) == theirs for root in (A, B))
        if ended and cloud_ok and devices_ok:
            break
        time.sleep(2)
    the_object = look(file_id)
    object_ok = the_object.get("trashed") is False and the_object.get("name") == name
    return done(passed=ended and cloud_ok and devices_ok and object_ok,
                the_record_ended=ended, a_new_box_holds_the_version=cloud_ok,
                both_folders_hold_it=devices_ok, the_object=the_object,
                old_box=look(box_id).get("trashed"), seconds=round(time.time() - began))


def one_case(case, sub, root_id, folder_id, timeout):
    name = f"{case}.txt"
    base = f"{sub}/{name}: the version that both devices synced\n".encode()
    theirs = f"{sub}/{name}: a save of another device before the deletion landed\n".encode()
    newest = f"{sub}/{name}: a new file under the name after the deletion\n".encode()
    report = {"case": case, "file": name}

    def done(**what):
        report.update(what)
        out(**report)
        return report

    w(os.path.join(A, sub, name), base)
    if wait_equal(sub, 600) is None or r(os.path.join(B, sub, name)) != base:
        return done(passed=False, why="the file did not reach the other folder")
    objects = named(folder_id, name)
    if len(objects) != 1 or objects[0].get("md5Checksum") != probe.md5(base):
        return done(passed=False, why="the cloud does not hold one object with the synced version")
    file_id = objects[0]["id"]

    if not stop_the_daemon():
        return done(passed=False, why="the daemon did not stop")
    os.remove(os.path.join(A, sub, name))
    if case != "seen":
        probe.overwrite(file_id, theirs)
    trashed = probe.js("PATCH", f"{API}/files/{file_id}?fields=id,modifiedTime", {"trashed": True})
    if case == "copy":
        probe.create(folder_id, name, newest)
    if case == "gone":
        status, _, raw = probe.call("DELETE", f"{API}/files/{file_id}")
        if status >= 300:
            return done(passed=False, why=f"the removal for good answered {status}: {raw[:200]!r}")
    store_the_record(the_record(root_id, file_id, f"{sub}/{name}", base))
    if not start_the_daemon():
        return done(passed=False, why="the daemon did not start")

    expected = {
        "back": {name: theirs},
        "copy": {name: newest, copy_name(name, ms_of(trashed["modifiedTime"])): theirs},
        "seen": {},
        "gone": {},
    }[case]
    began, deadline = time.time(), time.time() + timeout
    ended = cloud_ok = devices_ok = False
    while time.time() < deadline:
        ended = not any(d.get("id") == file_id for d in deletion_records())
        live = {f["name"]: f for f in children(folder_id) if f["name"].startswith(os.path.splitext(name)[0])}
        cloud_ok = sorted(live) == sorted(expected) and all(
            live[n].get("md5Checksum") == probe.md5(content) for n, content in expected.items())
        devices_ok = all(
            sorted(f for f in os.listdir(os.path.join(root, sub)) if f.startswith(os.path.splitext(name)[0])) == sorted(expected)
            and all(r(os.path.join(root, sub, n)) == content for n, content in expected.items())
            for root in (A, B))
        if ended and cloud_ok and devices_ok:
            break
        time.sleep(2)
    the_object = look(file_id)
    in_the_trash = case == "seen"
    object_ok = {
        "back": the_object.get("trashed") is False and the_object.get("name") == name,
        "copy": the_object.get("trashed") is False and the_object.get("name") in expected and the_object.get("name") != name,
        "seen": the_object.get("trashed") is True,
        "gone": the_object.get("status") == 404,
    }[case]
    return done(passed=ended and cloud_ok and devices_ok and object_ok,
                the_record_ended=ended, the_cloud_holds_what_the_case_expects=cloud_ok,
                both_folders_hold_it=devices_ok, the_object=the_object, stays_in_the_trash=in_the_trash,
                seconds=round(time.time() - began))


def run(path, only, timeout):
    if vt.daemon_pid() is None:
        sys.exit("drive_deletions: no vapord runs")
    if not os.path.exists(DB_DEFAULT):
        sys.exit(f"drive_deletions: no state database of the profile default at {DB_DEFAULT}")
    sub = f"t-deletions-{int(time.time())}"
    start_ms = int(time.time() * 1000)
    root = probe.find(path)
    w(os.path.join(A, sub, "first.txt"), f"{sub}/first.txt\n")
    if wait_equal(sub, 900, expect=["first.txt"]) is None:
        sys.exit("drive_deletions: the first file did not reach the other folder")
    folder_id = named(root["id"], sub)[0]["id"]
    verdict, failed = {"subfolder": sub}, False
    for case in [c for c in CASES if only in (None, c)]:
        run_case = folder_case if case == "folder" else lambda *args: one_case(case, *args)
        report = run_case(sub, root["id"], folder_id, timeout)
        verdict[case] = bool(report.get("passed"))
        failed = failed or not report.get("passed")
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    print("log:", json.dumps(vt.logscan(start_ms), ensure_ascii=False)[:2500], flush=True)
    sys.exit(1 if failed else 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["run"])
    ap.add_argument("path")
    ap.add_argument("--only", choices=CASES, default=None)
    ap.add_argument("--timeout", type=int, default=300, help="seconds that a case waits for its end")
    a = ap.parse_args()
    probe.refresh(json.loads(sys.stdin.read()))
    run(a.path, a.only, a.timeout)


if __name__ == "__main__":
    main()
