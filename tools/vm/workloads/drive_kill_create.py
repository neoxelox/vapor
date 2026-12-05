#!/usr/bin/env python3
"""drive_kill_create: the daemon of one device is killed after its
upload of a new file is in Google Drive and before it stored anything
about that upload. A second object of the same name, made a second
earlier, is there when the daemon is back. The device must find that
its own object is the later one of two, and put it in the trash.

  <command that prints the sign-in> | drive_kill_create.py <cloud folder> [count]

The device is the folder of profile `default` (~/VaporDrive). The
daemon reports the create of a new file inside the upload, before the
request goes out, and the tick that follows stores that report. A tick
comes four times a second and Drive takes longer to make the object,
so a plain kill finds the report on disk. The script makes the other
case, a tick whose writes the database did not take:

1. It writes the file and reads the state database until the record
   that the daemon writes before an upload is there. The upload leaves
   when that record is saved.
2. At that moment it takes the write lock of the state database, as a
   second program that writes to it would. It changes nothing. No tick
   can save from now on.
3. It reads the name in Drive until the object is there, kills the
   daemon (SIGKILL), and gives the lock back.

The script then reads the state database to say which kill came in
time: the record of the upload is there, and there is no row of the
sync index for the file and no record of a check that the device owes.

While no daemon runs, the script makes an object with the same content
and the tag of an upload under the same name, dated one second
earlier, as a second device would. The supervisor starts a new daemon.
At the end, for each file, the name must hold the object of the script
alone, the object of the device must be in the trash of Drive with its
content, and both local folders must hold the content. A run with no
kill that came in time tested nothing, and fails.

`<cloud folder>` starts at the top of the Drive. The sign-in is the
JSON document that `sign_in.py probe` prints. Only for the dedicated
test account, and only inside a guest.
"""
import argparse
import json
import os
import signal
import sqlite3
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to start outside a guest)
import drive_probe as probe  # noqa: E402
from drive_kills import PAUSES, wait_for_a_daemon  # noqa: E402
from drive_tests import A, B, r, w, wait_equal  # noqa: E402
from drive_twins import DB_DEFAULT, OWED, create_dated, named, stamp_ms  # noqa: E402


# The key of the record that the device writes before an upload
# starts with this, and its value holds the path of the file.
UPLOAD_RECORD = "upload.unrecorded."


def stored(sub, name, folder_id):
    """What the state database of the device holds about the file: a
    row of the sync index, the record that the device wrote before the
    upload, and a record of a check that the device owes. None when
    the database cannot be read."""
    try:
        con = sqlite3.connect(f"file:{DB_DEFAULT}?mode=ro", uri=True, timeout=5)
        try:
            row = con.execute(f"SELECT COUNT(*) FROM sync_index WHERE path_text LIKE '%/{sub}/{name}'").fetchone()[0]
            record = con.execute(
                f"SELECT COUNT(*) FROM state_entries WHERE key LIKE '{UPLOAD_RECORD}%' AND value LIKE '%/{sub}/{name}%'").fetchone()[0]
            owed = [value or "" for (value,) in con.execute(OWED).fetchall()]
        finally:
            con.close()
    except sqlite3.Error:
        return None
    tags = (f'"parentId":"{folder_id}"', f'"name":"{name}"')
    return {"index_row": row > 0, "upload_record": record > 0,
            "check_owed": any(all(tag in value for tag in tags) for value in owed)}


def recorded(sub, name):
    """Whether the record that the daemon writes before an upload of
    the file is in the state database. False when it cannot be read."""
    state = stored(sub, name, "")
    return bool(state and state["upload_record"])


def kill_before_a_tick_saves(folder_id, sub, name, timeout=300):
    """Returns the object of the device in Drive, with the daemon
    killed before a tick saved anything about the upload, or None."""
    deadline = time.time() + timeout
    while not recorded(sub, name):
        if time.time() > deadline:
            return None
        time.sleep(0.01)
    # The lock of a writer. Nothing is written: the transaction is
    # rolled back.
    hold = sqlite3.connect(DB_DEFAULT, isolation_level=None, timeout=0.05)
    try:
        while True:
            try:
                hold.execute("BEGIN IMMEDIATE")
                break
            except sqlite3.OperationalError:
                if time.time() > deadline:
                    return None
        own = None
        while own is None and time.time() < deadline:
            try:
                objects = named(folder_id, name)
            except Exception as error:
                print(json.dumps({"file": name, "a_read_of_the_name_failed": str(error)[:200]}), flush=True)
                objects = []
            own = objects[0] if objects else None
            if own is None:
                time.sleep(0.2)
        pid = vt.daemon_pid()
        if own is not None and pid is not None:
            os.kill(pid, signal.SIGKILL)
        return own
    finally:
        # No transaction is open when the lock was never taken.
        if hold.in_transaction:
            hold.execute("ROLLBACK")
        hold.close()


def in_the_trash_whole(file_id, content):
    """Whether the object is in the trash of Drive with the content
    that the device sent: taken out, and not deleted for good."""
    status, _, raw = probe.call("GET", f"{probe.API}/files/{file_id}?fields=id,trashed,md5Checksum")
    if status >= 300:
        return False
    read = json.loads(raw)
    return read.get("trashed") is True and read.get("md5Checksum") == probe.md5(content)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("path")
    ap.add_argument("count", type=int, nargs="?", default=5)
    a = ap.parse_args()
    probe.refresh(json.loads(sys.stdin.read()))
    if vt.daemon_pid() is None:
        sys.exit("drive_kill_create: no vapord runs")
    if not os.path.exists(DB_DEFAULT):
        sys.exit(f"drive_kill_create: no state database of the profile default at {DB_DEFAULT}")

    sub = f"t-killcreate-{int(time.time())}"
    start_ms = int(time.time() * 1000)
    root = probe.find(a.path)
    # A first file, so that the folder is in Drive before the first kill.
    w(os.path.join(A, sub, "first.txt"), f"{sub}/first.txt\n")
    if wait_equal(sub, 900, expect=["first.txt"]) is None:
        sys.exit("drive_kill_create: the first file did not reach the other folder")
    folder_id = named(root["id"], sub)[0]["id"]

    made, never_seen = {}, []
    for index in range(a.count):
        name = f"lost_{index:02d}.txt"
        content = f"{sub}/{name}\n".encode() * 20
        w(os.path.join(A, sub, name), content)
        own = kill_before_a_tick_saves(folder_id, sub, name)
        if own is None:
            never_seen.append(name)
            continue
        state = stored(sub, name, folder_id)
        in_time = state is not None and state["upload_record"] and not state["index_row"] and not state["check_owed"]
        earlier = stamp_ms(own["createdTime"]) - 1000
        created = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(earlier / 1000)) + f".{earlier % 1000:03d}Z"
        # The tag that an upload of a second device puts on its object.
        other = create_dated(folder_id, name, content, created, {"vaporOpId": f"twin-script-{name}"})
        made[name] = {"own": own["id"], "other": other["id"], "content": content, "in_time": in_time}
        print(json.dumps({"file": name, "the_database_at_the_kill": state, "the_kill_came_before_a_tick_saved_the_upload": in_time}), flush=True)
        if not wait_for_a_daemon():
            sys.exit("drive_kill_create: no daemon came back after a kill")

    deadline = time.time() + 900
    left = dict(made)
    while left and time.time() < deadline:
        for name, pair in list(left.items()):
            on_devices = all(r(os.path.join(root_dir, sub, name)) == pair["content"] for root_dir in (A, B))
            alone = [f["id"] for f in named(folder_id, name)] == [pair["other"]]
            if on_devices and alone and in_the_trash_whole(pair["own"], pair["content"]):
                del left[name]
        if left:
            time.sleep(5)

    not_settled = []
    for name, pair in left.items():
        ids = [f["id"] for f in named(folder_id, name)]
        not_settled.append({"file": name, "objects": len(ids), "own_still_there": pair["own"] in ids,
                            "own_in_the_trash_whole": in_the_trash_whole(pair["own"], pair["content"]),
                            "the_kill_came_before_a_tick_saved_the_upload": pair["in_time"]})
    copies = [f"{side}: {entry}" for root_dir, side in ((A, "device"), (B, "cloud"))
              for entry in sorted(os.listdir(os.path.join(root_dir, sub))) if "~conflict-" in entry]
    in_time = sum(1 for pair in made.values() if pair["in_time"])
    verdict = {
        "folder": sub,
        "files": a.count,
        "kills_at_a_create": len(made),
        "kills_before_a_tick_saved_the_upload": in_time,
        "own_object_in_the_trash_and_the_other_kept": len(made) - len(left),
        "not_settled": not_settled,
        "never_seen_in_drive": never_seen,
        "copies": copies,
        "crash_loop_pauses_acknowledged": PAUSES["acknowledged"],
    }
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    if in_time == 0:
        print("NO KILL IN TIME: every kill came after a tick saved the report of the create, so the run tested nothing", flush=True)
    print("log:", json.dumps(vt.logscan(start_ms), ensure_ascii=False)[:2500], flush=True)
    sys.exit(1 if left or copies or never_seen or in_time == 0 else 0)


if __name__ == "__main__":
    main()
