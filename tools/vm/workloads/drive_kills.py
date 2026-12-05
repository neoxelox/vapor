#!/usr/bin/env python3
"""drive_kills: one device saves files through Google Drive while its
daemon is killed, and no save of that device may become a copy named
after it.

  drive_kills.py [--files N] [--saves S] [--kills K] [--deletes D] [--gap SECONDS] [--quiet S]

The device is the folder of profile `default` (~/VaporDrive). It saves
N files in turn, S saves in all, with a pause of up to --gap seconds
between two saves, and kills `vapord` with SIGKILL K times at random
saves. The supervisor starts a new daemon (after a pause of its
crash-loop guard, the run acknowledges the pause as a user does), and
the saves go on while no daemon runs and in the seconds after the start: a kill after an upload
reached Drive and before the daemon recorded it is the case under test.
After D of the kills, the file just saved is deleted at once, while no
daemon runs, and saved no more: it must stay deleted on both sides.

The folder of profile `second` (~/VaporDrive2) on the same Drive folder
writes nothing. It shows what the cloud holds. At the end, for each
file, the last save must hold the name on this device and in the cloud,
and no file may have a conflict copy of any name. The report gives the
number of saves, of kills, and of copies, and the files whose name
holds another save. A run with fewer kills than asked for fails.
"""
import argparse
import json
import os
import random
import signal
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402
from drive_tests import A, B, r, w, wait_equal, wait_settled  # noqa: E402


def device_id():
    try:
        with open(os.path.join(vt.VDIR, "vapor.json")) as fh:
            return json.load(fh).get("deviceId")
    except (OSError, ValueError):
        return None


def save(path, name, number):
    # One length for every save, so a save is also an edit that keeps
    # the size of the file.
    w(path, f"{name}: save {number:06d}\n")


def kill_the_daemon():
    pid = vt.daemon_pid()
    if pid is None:
        return False
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        return False
    return True


PAUSES = {"acknowledged": 0}


def wait_for_a_daemon(timeout=120):
    """Waits for the daemon that the supervisor starts. Kills in a row
    put the supervisor's crash-loop guard on pause, as it should: the
    run then does what a user does, `vapor service acknowledge` and a
    start, and counts it."""
    t0 = time.time()
    while time.time() - t0 < timeout:
        if vt.daemon_pid() is not None:
            return True
        status = vt.vapor_json("service", "status") or {}
        if (status.get("crashLoop") or {}).get("paused"):
            vt.vapor("service", "acknowledge")
            vt.vapor("service", "start")
            PAUSES["acknowledged"] += 1
        time.sleep(0.5)
    return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--files", type=int, default=21)
    ap.add_argument("--saves", type=int, default=370)
    ap.add_argument("--kills", type=int, default=15)
    ap.add_argument("--deletes", type=int, default=5, help="kills after which the file just saved is deleted")
    ap.add_argument("--gap", type=float, default=3.0, help="the longest pause between two saves, in seconds")
    ap.add_argument("--quiet", type=int, default=60, help="seconds with nothing to do before the folders are judged")
    ap.add_argument("--seed", type=int, default=None)
    a = ap.parse_args()
    seed = a.seed if a.seed is not None else int(time.time())
    rng = random.Random(seed)
    device = device_id()
    if not device:
        sys.exit("drive_kills: vapor.json holds no deviceId: run `vapor init` first")
    if vt.daemon_pid() is None:
        sys.exit("drive_kills: no vapord runs")

    sub = f"t-kills-{int(time.time())}"
    names = [f"doc{i:02d}.txt" for i in range(a.files)]
    start_ms = int(time.time() * 1000)
    for name in names:
        save(os.path.join(A, sub, name), name, 0)
    if wait_equal(sub, 900, expect=names) is None:
        sys.exit(f"drive_kills: the {a.files} first files did not reach the other folder")

    kill_at = set(rng.sample(range(1, a.saves), min(a.kills, a.saves - 1)))
    delete_at = set(rng.sample(sorted(kill_at), min(a.deletes, len(kill_at), a.files - 1)))
    last = {name: 0 for name in names}
    deleted = []
    kills = 0
    for number in range(1, a.saves + 1):
        live = [name for name in names if name not in deleted]
        name = live[number % len(live)]
        save(os.path.join(A, sub, name), name, number)
        last[name] = number
        # A kill that finds no daemon (the supervisor is starting the
        # next one) waits for it, so every planned kill happens.
        if number in kill_at and wait_for_a_daemon() and kill_the_daemon():
            kills += 1
            line = {"kill": kills, "after_save": number, "file": name}
            if number in delete_at:
                os.remove(os.path.join(A, sub, name))
                deleted.append(name)
                line["deleted"] = True
            print(json.dumps(line), flush=True)
        time.sleep(rng.uniform(0.0, a.gap))

    if not wait_for_a_daemon():
        sys.exit("drive_kills: no daemon came back after the last kill")
    # Both folders hold the same files, and nothing changed for a
    # while: a copy of a version, when one is made, comes after the file.
    equal = wait_settled(sub, a.quiet, timeout=1800)

    copies, replaced, other_copies, wrong, back = [], [], [], [], []
    held = {}
    for root, side in ((A, "device"), (B, "cloud")):
        for entry in sorted(os.listdir(os.path.join(root, sub))):
            if f"~conflict-{device}-" in entry:
                copies.append(f"{side}: {entry}")
            elif "~conflict-replaced-" in entry:
                replaced.append(f"{side}: {entry}")
            elif "~conflict-" in entry:
                # One device writes here: a copy under any other name
                # is as wrong as one named after it.
                other_copies.append(f"{side}: {entry}")
        for name in deleted:
            if os.path.lexists(os.path.join(root, sub, name)):
                back.append(f"{side}: {name}")
        for name in names:
            if name in deleted:
                continue
            content = (r(os.path.join(root, sub, name)) or b"").decode(errors="replace").strip()
            held[(side, name)] = content
            if content != f"{name}: save {last[name]:06d}":
                wrong.append({"side": side, "file": name, "holds": content, "last_save": last[name]})

    kept = [name for name in names if name not in deleted]
    holds_the_last = {
        side: sum(1 for name in kept if held[(side, name)] == f"{name}: save {last[name]:06d}")
        for side in ("device", "cloud")
    }
    report = {
        "folder": sub,
        "seed": seed,
        "files": a.files,
        "saves": a.saves,
        "kills": kills,
        "crash_loop_pauses_acknowledged": PAUSES["acknowledged"],
        "copies_named_after_the_device": len(copies),
        "replaced_copies": len(replaced),
        "other_copies": len(other_copies),
        "deleted_after_a_kill": len(deleted),
        "deleted_files_back": len(back),
        "the_name_holds_the_last_save": {side: f"{count} of {len(kept)}" for side, count in holds_the_last.items()},
        "both_folders_equal": equal,
    }
    print("total:", json.dumps(report), flush=True)
    for item in copies + replaced + other_copies:
        print("COPY", item, flush=True)
    for item in wrong:
        print("NOT THE LAST SAVE", json.dumps(item), flush=True)
    for item in back:
        print("DELETED AND BACK", item, flush=True)
    if kills < len(kill_at):
        print(f"FEWER KILLS: {kills} of {len(kill_at)}", flush=True)
    print("log:", json.dumps(vt.logscan(start_ms), ensure_ascii=False)[:2500], flush=True)
    failed = copies or replaced or other_copies or wrong or back or not equal or kills < len(kill_at)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
