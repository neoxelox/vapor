#!/usr/bin/env python3
"""drive_saves: one device saves a file again, in place, while Vapor
sends it to Google Drive. Every version that Drive stored must be one
whole save of the device, never the start of one save and the end of
the next.

  drive_saves.py run [--size BYTES] [--saves N] [--gap SECONDS] [--save-seconds S] [--keep-time] [--quiet S] [--seed N]
  <command that prints the sign-in> | drive_saves.py versions <cloud folder> <ledger>
  <command that prints the sign-in> | drive_saves.py session <cloud folder>

`run` writes one file in the folder of profile `default` (~/VaporDrive)
and saves it N times with a pause of up to --gap seconds. A save writes
the whole file again, block by block, with the same size, and takes
--save-seconds: an upload that reads the file meanwhile gets blocks of
two saves. Each block starts with the number of its save, so a mix
shows which saves it holds. With `--keep-time` every second save puts
the modification time of the file back, as some programs do: a look at
the size and the time of the file cannot see that save. The last save
always gets a new time.

The folder of profile `second` (~/VaporDrive2) on the same Drive folder
writes nothing. It shows what the cloud holds. `run` reads each version
that arrives there, and fails when one is no whole save. At the end
both folders must hold the last save, with no conflict copy. A run in
which no upload waited for its file tested nothing, and fails: make the
file larger or the pause shorter. Above 5 MiB an upload goes in chunks.

`run` writes a ledger, the checksum of each save, to the shared folder
and prints its path. `versions` reads the list of versions that Drive
keeps for the file and compares each one with the ledger. That list
also holds a version that the next upload replaced before the second
device took it. For a version that is no save of the device it reads
the bytes and says which saves they come from.

`session` asks Drive one question: whether a DELETE of the address of
an upload session ends the session. It opens a session in the cloud
folder, sends one part, deletes, and asks the session where it is.

`<cloud folder>` starts at the top of the Drive. The sign-in is the
JSON document that `sign_in.py probe` prints. Only for the dedicated
test account, and only inside a guest.
"""
import argparse
import hashlib
import json
import os
import random
import re
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to start outside a guest)
import drive_probe as probe  # noqa: E402
from drive_tests import A, B, r, wait_equal, wait_settled  # noqa: E402

BLOCK = 64 * 1024
NAME = "ledger.bin"
HEAD = re.compile(rb"^save (\d{6}) block (\d{6})\n")
# The profile `default` that `vapor init` makes keeps its state in the
# database of the runtime directory, not under `profiles/`.
DB_DEFAULT = vt.VDIR + "/state/vapor.sqlite"
# How the queue names an upload that waits for its file.
WAITS_FOR_ITS_FILE = "waits for its file to stay the same"


def one_save(fill, save, blocks):
    """The bytes of one save: each block starts with the number of the
    save and its own number, and the rest is the same in every save."""
    parts = []
    for index in range(blocks):
        head = f"save {save:06d} block {index:06d}\n".encode()
        parts.append(head + fill[len(head):])
    return b"".join(parts)


def saves_in(data):
    """Which saves the blocks of `data` come from, as runs of blocks:
    [first block, last block, save]. A block with no number is save -1."""
    runs = []
    for index in range(0, max(1, len(data) // BLOCK)):
        found = HEAD.match(data[index * BLOCK:index * BLOCK + 32])
        save = int(found.group(1)) if found else -1
        if runs and runs[-1][2] == save:
            runs[-1][1] = index
        else:
            runs.append([index, index, save])
    return runs


def save_in_place(path, data, seconds, keep_time):
    before = os.stat(path)
    pause = seconds / max(1, len(data) // BLOCK)
    with open(path, "r+b") as fh:
        for at in range(0, len(data), BLOCK):
            fh.seek(at)
            fh.write(data[at:at + BLOCK])
            fh.flush()
            if pause:
                time.sleep(pause)
    if keep_time:
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))


def queue_rows(sub):
    return vt.db_rows(
        "SELECT id, state, wait_count, COALESCE(last_error, '') FROM queue_intents "
        f"WHERE kind = 'upload' AND path_text LIKE '%/{sub}/{NAME}'",
        db=DB_DEFAULT,
    )


class Watch(threading.Thread):
    """Follows the run from the outside: how many times the upload of
    the file waited for the file, and every version that the second
    folder held."""

    def __init__(self, sub, sums):
        super().__init__(daemon=True)
        self.sub, self.sums = sub, sums
        self.done = threading.Event()
        self.waits, self.seen_waits = 0, {}
        self.arrived, self.mixed, self.last_stat = [], [], None

    def run(self):
        while not self.done.is_set():
            self.look()
            time.sleep(0.1)
        self.look()

    def look(self):
        for intent, _, waits, reason in queue_rows(self.sub):
            if WAITS_FOR_ITS_FILE not in reason:
                continue
            # The count goes back to zero when the upload runs again.
            if waits > self.seen_waits.get(intent, 0):
                self.waits += waits - self.seen_waits.get(intent, 0)
            self.seen_waits[intent] = waits
        path = os.path.join(B, self.sub, NAME)
        try:
            st = os.stat(path)
        except OSError:
            return
        stat = (st.st_ino, st.st_mtime_ns, st.st_size)
        if stat == self.last_stat:
            return
        data = r(path)
        if data is None:
            return
        self.last_stat = stat
        save = self.sums.get(hashlib.md5(data).hexdigest())
        if save is None:
            self.mixed.append(saves_in(data))
        elif not self.arrived or self.arrived[-1] != save:
            self.arrived.append(save)


def run(a):
    seed = a.seed if a.seed is not None else int(time.time())
    rng = random.Random(seed)
    if vt.daemon_pid() is None:
        sys.exit("drive_saves: no vapord runs")
    blocks = max(1, a.size // BLOCK)
    fill = random.Random(seed).randbytes(BLOCK)
    sub = f"t-saves-{int(time.time())}"
    path = os.path.join(A, sub, NAME)
    start_ms = int(time.time() * 1000)

    sums = {}
    first = one_save(fill, 0, blocks)
    sums[hashlib.md5(first).hexdigest()] = 0
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(first)
    took = wait_equal(sub, 1800, expect=[NAME])
    if took is None:
        sys.exit("drive_saves: the first version did not reach the other folder")
    print(json.dumps({"folder": sub, "bytes": blocks * BLOCK, "first_version_on_the_other_folder_after_s": round(took)}), flush=True)

    watch = Watch(sub, sums)
    watch.start()
    in_flight = 0
    for save in range(1, a.saves + 1):
        data = one_save(fill, save, blocks)
        sums[hashlib.md5(data).hexdigest()] = save
        # The last save is one that every look can see.
        keep_time = a.keep_time and save % 2 == 0 and save != a.saves
        leased = any(state == "leased" for _, state, _, _ in queue_rows(sub))
        in_flight += leased
        save_in_place(path, data, a.save_seconds, keep_time)
        print(json.dumps({"save": save, "an_upload_of_the_file_was_at_work": leased, "kept_the_time": keep_time}), flush=True)
        if save != a.saves:
            time.sleep(rng.uniform(0.2, a.gap))

    equal = wait_settled(sub, a.quiet, timeout=3600)
    watch.done.set()
    watch.join()

    last = hashlib.md5(one_save(fill, a.saves, blocks)).hexdigest()
    holds, copies = {}, []
    for root, side in ((A, "device"), (B, "cloud")):
        held = r(os.path.join(root, sub, NAME))
        holds[side] = held is not None and hashlib.md5(held).hexdigest() == last
        copies += [f"{side}: {entry}" for entry in sorted(os.listdir(os.path.join(root, sub))) if entry != NAME and not vt.is_internal(entry)]
    log = vt.logscan(start_ms)
    stored_other_bytes = sum(item["count"] for item in log if "stored other bytes" in item["sample"])

    ledger = os.path.join(vt.OUT, f"{sub}.json")
    os.makedirs(vt.OUT, exist_ok=True)
    with open(ledger, "w") as fh:
        json.dump({"folder": sub, "file": NAME, "saves": a.saves, "sums": sums}, fh)

    report = {
        "folder": sub,
        "seed": seed,
        "bytes": blocks * BLOCK,
        "saves": a.saves,
        "saves_made_while_an_upload_of_the_file_was_at_work": in_flight,
        "uploads_that_waited_for_the_file": watch.waits,
        "saves_that_reached_the_other_folder": watch.arrived,
        "versions_on_the_other_folder_that_are_no_save": len(watch.mixed),
        "the_cloud_stored_other_bytes_than_planned": stored_other_bytes,
        "the_name_holds_the_last_save": holds,
        "other_entries_in_the_folder": len(copies),
        "both_folders_equal": equal,
        "ledger": ledger,
    }
    print("total:", json.dumps(report), flush=True)
    for runs in watch.mixed:
        print("NO SAVE OF THE DEVICE", json.dumps(runs[:40]), flush=True)
    for item in copies:
        print("COPY", item, flush=True)
    if watch.waits == 0:
        print("NO UPLOAD WAITED: no save came during an upload, so the run tested nothing", flush=True)
    print("log:", json.dumps(log, ensure_ascii=False)[:2500], flush=True)
    failed = watch.mixed or copies or stored_other_bytes or not equal or not all(holds.values()) or watch.waits == 0
    sys.exit(1 if failed else 0)


def versions(path, ledger_path):
    with open(ledger_path) as fh:
        ledger = json.load(fh)
    sums = ledger["sums"]
    doc = probe.find(f"{path}/{ledger['folder']}/{ledger['file']}")
    head = probe.js("GET", f"{probe.API}/files/{doc['id']}?fields=md5Checksum").get("md5Checksum")
    listed = probe.revisions(doc["id"])
    no_save = 0
    for number, version in enumerate(listed):
        save = sums.get(version.get("md5Checksum", ""))
        line = {"version": number, "time": version.get("modifiedTime"), "bytes": version.get("size")}
        if save is not None:
            line["save"] = save
        else:
            no_save += 1
            status, _, raw = probe.call("GET", f"{probe.API}/files/{doc['id']}/revisions/{version['id']}?alt=media")
            line["NO SAVE OF THE DEVICE"] = saves_in(raw)[:40] if status < 300 else f"its bytes could not be read ({status})"
        print(json.dumps(line), flush=True)
    verdict = {
        "saves_of_the_device": ledger["saves"] + 1,
        "versions_in_drive": len(listed),
        "versions_that_are_no_save": no_save,
        "the_name_holds_the_last_save": sums.get(head or "") == ledger["saves"],
    }
    print("verdict:", json.dumps(verdict), flush=True)
    sys.exit(0 if listed and no_save == 0 and verdict["the_name_holds_the_last_save"] else 1)


def session(path):
    folder = probe.find(path)
    unit = 256 * 1024
    content = os.urandom(3 * unit)
    name = f"session-{int(time.time())}.bin"
    metadata = {"name": name, "parents": [folder["id"]]}
    status, headers, raw = probe.call(
        "POST", f"{probe.UPLOAD}/files?uploadType=resumable&fields=id",
        {"Content-Type": "application/json", "X-Upload-Content-Length": str(len(content))}, json.dumps(metadata).encode())
    if status >= 300:
        sys.exit(f"drive_saves: the session did not open ({status}): {raw[:200]!r}")
    address = headers.get("Location") or headers.get("location")
    where = {"Content-Range": f"bytes */{len(content)}"}
    first, _, _ = probe.call("PUT", address, {"Content-Range": f"bytes 0-{unit - 1}/{len(content)}"}, content[:unit])
    asked_before, before_headers, _ = probe.call("PUT", address, where, b"")
    deleted, _, deleted_body = probe.call("DELETE", address)
    asked_after, _, _ = probe.call("PUT", address, where, b"")
    rest, _, rest_body = probe.call("PUT", address, {"Content-Range": f"bytes {unit}-{len(content) - 1}/{len(content)}"}, content[unit:])
    made = rest in (200, 201)
    if made:
        probe.js("PATCH", f"{probe.API}/files/{json.loads(rest_body)['id']}?fields=id,trashed", {"trashed": True})
    print(json.dumps({
        "first_part": first,
        "asked_before_the_delete": [asked_before, before_headers.get("Range") or before_headers.get("range")],
        "delete": deleted,
        "delete_says": deleted_body[:120].decode(errors="replace"),
        "asked_after_the_delete": asked_after,
        "rest_after_the_delete": rest,
        "the_delete_ended_the_session": not made and asked_after >= 400,
        "an_object_was_made_and_put_in_the_trash": made,
    }), flush=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="command", required=True)
    ru = sub.add_parser("run")
    ru.add_argument("--size", type=int, default=24 * 1024 * 1024, help="bytes of the file; above 5 MiB an upload goes in chunks")
    ru.add_argument("--saves", type=int, default=12)
    ru.add_argument("--gap", type=float, default=6.0, help="the longest pause between two saves, in seconds")
    ru.add_argument("--save-seconds", type=float, default=1.0, help="how long one save takes to write the file")
    ru.add_argument("--keep-time", action="store_true", help="every second save puts the modification time of the file back")
    ru.add_argument("--quiet", type=int, default=60, help="seconds with nothing to do before the folders are judged")
    ru.add_argument("--seed", type=int, default=None)
    ve = sub.add_parser("versions")
    ve.add_argument("path")
    ve.add_argument("ledger")
    se = sub.add_parser("session")
    se.add_argument("path")
    a = ap.parse_args()
    if a.command == "run":
        run(a)
    # The ones that talk to Drive read the sign-in on stdin.
    probe.refresh(json.loads(sys.stdin.read()))
    if a.command == "versions":
        versions(a.path, a.ledger)
    session(a.path)


if __name__ == "__main__":
    main()
