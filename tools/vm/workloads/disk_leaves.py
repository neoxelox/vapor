#!/usr/bin/env python3
"""disk_leaves: a disk that leaves a folder of a sync root, with the
installed daemon.

  disk_leaves.py local    a disk over the folder `docs` of ~/Vapor
  disk_leaves.py cloud    a disk over the folder `docs` of the cloud folder

Each case syncs `docs/edited.txt` and `docs/removed.txt`, attaches a
disk image over `docs` on one side, edits `edited.txt` on the other
side while the disk hides it, and runs a scan of everything while the
disk is there. When the disk leaves, the edit
must reach the side of the disk with no `vapor reconcile`. Then the
user removes `removed.txt` on the side of the disk: it must leave the
other side and stay gone.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to run outside a guest)

EDIT_DEADLINE = 60
REMOVAL_DEADLINE = 60
STAYS_GONE = 30


def read(path):
    try:
        with open(path, "rb") as f:
            return f.read()
    except OSError:
        return None


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def wait_for(what, deadline, check):
    start = time.monotonic()
    while time.monotonic() - start < deadline:
        if check():
            return time.monotonic() - start
        time.sleep(0.5)
    raise SystemExit(f"FAIL: {what} within {deadline} s")


def hdiutil(*arguments):
    done = subprocess.run(["hdiutil", *arguments], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: hdiutil {arguments[0]}: {done.stderr.strip()}")
    return done.stdout


def attach(image, at):
    out = hdiutil("attach", "-nobrowse", "-noautoopen", "-mountpoint", at, image)
    return next(line.split()[0] for line in out.splitlines() if line.startswith("/dev/disk"))


def detach(device):
    """Another program of macOS can hold a disk for a moment, a new one above all."""
    for _ in range(10):
        if subprocess.run(["hdiutil", "detach", "-quiet", device]).returncode == 0:
            return
        time.sleep(0.5)
    hdiutil("detach", device)


def run(side):
    docs_here = os.path.join(vt.LOCAL, "docs")
    docs_cloud = os.path.join(vt.CLOUD, "docs")
    covered, other = (docs_here, docs_cloud) if side == "local" else (docs_cloud, docs_here)
    write(os.path.join(docs_here, "edited.txt"), b"the first version\n")
    write(os.path.join(docs_here, "removed.txt"), b"to be removed\n")
    wait_for("the two files in the cloud", 120, lambda: read(os.path.join(docs_cloud, "removed.txt")) is not None
             and read(os.path.join(docs_cloud, "edited.txt")) == b"the first version\n")
    vt.wait_quiet(timeout=120, verbose=False)

    scratch = tempfile.mkdtemp(prefix="disk-leaves-")
    image = os.path.join(scratch, "over-docs.dmg")
    hdiutil("create", "-size", "16m", "-fs", "APFS", "-volname", "overdocs", image)
    device = attach(image, covered)
    print(f"[{side}] a disk is mounted over {covered}")
    try:
        time.sleep(5)
        write(os.path.join(other, "edited.txt"), b"edited while the disk was there\n")
        time.sleep(10)
        vt.wait_quiet(timeout=120, verbose=False)
        # A scan of everything while the disk is there, as the daily
        # one: it sets the files that the disk hides aside.
        code, _, err = vt.vapor("reconcile")
        if code != 0:
            raise SystemExit(f"FAIL: vapor reconcile: {err}")
        vt.wait_quiet(timeout=120, verbose=False)
        on_disk = [name for name in os.listdir(covered) if not name.startswith(".")]
        if on_disk:
            raise SystemExit(f"FAIL: the disk holds {on_disk}")
    except SystemExit as failure:
        print(failure)
        raise
    finally:
        detach(device)
        shutil.rmtree(scratch, ignore_errors=True)
    print(f"[{side}] the disk left; no reconcile is asked for")

    took = wait_for("the edit on the side of the disk", EDIT_DEADLINE,
                    lambda: read(os.path.join(covered, "edited.txt")) == b"edited while the disk was there\n")
    print(f"[{side}] the edit reached the side of the disk in {took:.1f} s")
    vt.wait_quiet(timeout=120, verbose=False)

    os.remove(os.path.join(covered, "removed.txt"))
    took = wait_for("the removal on the other side", REMOVAL_DEADLINE,
                    lambda: read(os.path.join(other, "removed.txt")) is None)
    print(f"[{side}] the removal reached the other side in {took:.1f} s")
    time.sleep(STAYS_GONE)
    vt.wait_quiet(timeout=120, verbose=False)
    for root in (covered, other):
        if read(os.path.join(root, "removed.txt")) is not None:
            raise SystemExit(f"FAIL: removed.txt came back in {root}")
    print(f"[{side}] removed.txt stays gone on both sides")
    trees = vt.compare()
    if not trees["converged"] or trees["conflict_copies"]:
        raise SystemExit(f"FAIL: the trees differ: {trees['samples']}")
    print(f"[{side}] PASS")


if __name__ == "__main__":
    if len(sys.argv) != 2 or sys.argv[1] not in ("local", "cloud"):
        sys.exit(__doc__)
    run(sys.argv[1])
