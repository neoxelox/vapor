#!/usr/bin/env python3
"""drive_versions: the check after an overwrite of a file in Google
Drive knows the two versions of its upload by their ids. This tool
asks Drive what the ids are, and makes the cases that only an id can
tell apart, with an installed Vapor.

  <command that prints the sign-in> | drive_versions.py ids <folder> [rounds]
  <command that prints the sign-in> | drive_versions.py run <cloud folder> [--rounds N] [--only CASE] [--timeout SECONDS]

`ids` asks the Drive API, with the requests that the provider sends,
in a folder of its own inside `<folder>`, which it puts in the trash
at the end. `<folder>` is not the synced folder. One line of JSON for
each fact:

- `one_writer`: the last look at a file names the version under the
  name, and the answer of an overwrite names the version that it
  wrote, for the same contents written many times.
- `resumable`: the answer of the last chunk names the version too.
- `two_writers`: two writers overwrite one file at one moment. Each
  answer gives a content and an id, and the list of the versions must
  hold that id with that content.
- `base_again`: the content of a file written again over another
  content is another version.

`run` makes six cases, `--rounds` times each. The device is the
folder of profile `default` (~/VaporDrive), and the folder of profile
`second` (~/VaporDrive2) on the same Drive folder only reads. In each
round the device saves a file over a version that is in Drive. The
script reads the state database until the record of the check holds
the id of the version that the upload wrote, and stops the daemon at
that moment (SIGSTOP). It compares the two ids of the record with the
list of the versions. Then it writes to the file as other writers do,
kills the stopped daemon (SIGKILL), and the supervisor starts a new
one, which runs the check from the record. The supervisor kills a
daemon that does not answer for 30 seconds, and one case takes longer,
so the script stops the supervisor too and lets it go on after the
kill.

A write that must count as a write of the moment of the upload gets
its time from the script, 200 or 300 ms from the time of the version
of the upload, as a writer can set it. The other writes get the time
of Drive.

- `return`: another device wrote in the moment of the upload, then
  the file got other content, and much later the content of the upload
  again. The content of the upload is in the list two times. The write
  of the moment must be kept as a `~conflict-replaced` copy.
- `back`: a program that keeps the tag of the file wrote the content
  that the upload replaced again, right after the upload. That version
  holds the name. The version of the upload must be kept as a copy.
- `tagged`: the same write as in `back`, with the tag of an upload of
  another device. An upload of Vapor never writes the content that it
  found, so that upload did not start from the content that this
  upload replaced, and its check keeps nothing of this moment. The
  version of the upload must be kept as a copy.
- `late`: another device wrote right after the upload, and wrote the
  same content again later, with the tag of an upload. The later
  version holds the name. The version of the upload must be kept as a
  copy.

Two more cases test a write that left no record of its outcome. The
script stops the daemon and its supervisor in an upload of 24 MiB,
the moment the record of the upload is in the state database, and
kills the daemon before the last chunk. It then writes what the
upload would have met and done: a write of another device (18 MiB),
then the content of the upload with the op-id of the record. A round
whose daemon was gone before the kill, whose upload landed before the
kill, or whose daemon stored a check of the upload is not counted.
After the time of the commit the script writes once more, so a later
write holds the name. The next daemon must keep two versions as
copies: the write of the other device, which the lost upload replaced
unseen, and the version of the lost upload, which the later write
replaced.

- `lost`: another device that runs Vapor wrote over the lost write,
  so the object carries the tag of that device.
- `lost-back`: a program that keeps the tag put the base back, so the
  object reads as unchanged.

Each round ends when the copies are in the cloud folder with the
content of their versions, both local folders hold them, and the name
holds what Drive holds (not checked for the two cases above), or
after `--timeout` seconds with no such copies. A round
whose check ended before the daemon stopped tested nothing and is not
counted; a case with no counted round fails.

`<cloud folder>` and `<folder>` start at the top of the Drive. The
sign-in is the JSON document that `sign_in.py probe` prints. Only for
the dedicated test account, and only inside a guest.
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vt  # noqa: E402  (refuses to start outside a guest)
import drive_probe as probe  # noqa: E402
from drive_kills import PAUSES, wait_for_a_daemon  # noqa: E402
from drive_tests import A, B, r, w, wait_equal  # noqa: E402
from drive_twins import DB_DEFAULT, OWED, children, named  # noqa: E402

API, UPLOAD = probe.API, probe.UPLOAD
# What the provider asks for in its last look at a file and in the
# answer of a commit.
FIELDS = probe.FILE_FIELDS + ",headRevisionId"
LISTED = "revisions(id,md5Checksum,modifiedTime)"
# The times that the provider adds to the time of a commit: a write
# counts as one of the moment of an upload from this long before the
# version of the upload to this long after it.
SLACK_BEFORE_MS, SLACK_AFTER_MS = 30_000, 1_000


def out(fact, **what):
    print(json.dumps({"fact": fact, **what}, ensure_ascii=False), flush=True)


def look(file_id):
    return probe.js("GET", f"{API}/files/{file_id}?fields={FIELDS}")


def listed(file_id):
    return probe.all_revisions(file_id, LISTED)


def iso(ms):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(ms // 1000)) + f".{ms % 1000:03d}Z"


def write(file_id, content, tag=None, at_ms=None):
    """An overwrite as the provider sends a small file. With no `tag`
    the write keeps the tag that the file has."""
    metadata = {}
    if tag:
        metadata["appProperties"] = {"vaporOpId": tag}
    if at_ms is not None:
        metadata["modifiedTime"] = iso(at_ms)
    headers, body = probe.multipart(metadata, content)
    status, _, raw = probe.call("PATCH", f"{UPLOAD}/files/{file_id}?uploadType=multipart&fields={FIELDS}", headers, body)
    if status >= 300:
        raise RuntimeError(f"an overwrite answered {status}: {raw[:300]!r}")
    return json.loads(raw)


def listed_with(file_id, ids, timeout=10):
    """The list of the versions, read until it holds every id."""
    deadline = time.time() + timeout
    while True:
        versions = listed(file_id)
        if all(any(v["id"] == i for v in versions) for i in ids) or time.time() > deadline:
            return versions
        time.sleep(0.2)


def content_of(versions, version_id):
    return next((v.get("md5Checksum") for v in versions if v["id"] == version_id), None)


# ---------------------------------------------------------------------
# ids: what Drive says
# ---------------------------------------------------------------------

def ids_one_writer(root, rounds):
    doc = probe.create(root, "one-writer.txt", b"content 0\n")
    looks_ok, answers_ok, written = 0, 0, []
    for n in range(rounds):
        # Three contents in turn: each one is in the list many times.
        content = f"content {(n + 1) % 3}\n".encode()
        before = look(doc["id"])
        answer = write(doc["id"], content, tag=f"probe-{n}")
        versions = listed_with(doc["id"], [before.get("headRevisionId"), answer.get("headRevisionId")])
        looks_ok += before.get("headRevisionId") is not None and content_of(versions, before["headRevisionId"]) == before.get("md5Checksum")
        answers_ok += (answer.get("headRevisionId") is not None and answer.get("md5Checksum") == probe.md5(content)
                       and content_of(versions, answer["headRevisionId"]) == probe.md5(content)
                       and answer["headRevisionId"] != before.get("headRevisionId"))
        written.append(answer.get("headRevisionId"))
    versions = listed(doc["id"])
    holds = looks_ok == rounds and answers_ok == rounds and len(set(written)) == rounds
    out("one_writer", rounds=rounds, a_look_named_the_version_under_the_name=looks_ok, an_answer_named_the_version_that_it_wrote=answers_ok,
        ids_of_the_writes=len(set(written)), versions_listed=len(versions), contents_listed=len({v.get("md5Checksum") for v in versions}), holds=holds)
    return holds


def ids_resumable(root):
    doc = probe.create(root, "resumable.bin", b"base\n")
    content = os.urandom((256 << 10) + 1000)
    before = look(doc["id"])
    statuses, answer = probe.resumable("PATCH", f"{UPLOAD}/files/{doc['id']}?uploadType=resumable&fields={FIELDS}",
                                       {"appProperties": {"vaporOpId": "probe-resumable"}}, content, 256 << 10)
    versions = listed_with(doc["id"], [answer.get("headRevisionId")])
    holds = (answer.get("headRevisionId") is not None and content_of(versions, answer["headRevisionId"]) == probe.md5(content)
             and answer["headRevisionId"] != before.get("headRevisionId"))
    out("resumable", chunks=[status for status, _ in statuses], the_last_chunk_named_the_version_that_it_wrote=holds, holds=holds)
    return holds


def ids_two_writers(root, rounds):
    both_landed, one_version, own_version, named_the_other, head_ok = 0, 0, 0, 0, 0
    for n in range(rounds):
        doc = probe.create(root, f"two-writers-{n}.txt", f"base {n}\n".encode())
        edits = [f"edit of writer one, round {n}\n".encode(), f"edit of writer two, longer, round {n}\n".encode()]
        answers, gate = [None, None], threading.Barrier(2)

        def writer(i):
            gate.wait()
            try:
                answers[i] = write(doc["id"], edits[i], tag=f"probe-{n}-{i}")
            except RuntimeError as error:
                answers[i] = {"error": str(error)[:200]}

        threads = [threading.Thread(target=writer, args=(i,)) for i in range(2)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        versions = listed_with(doc["id"], [a.get("headRevisionId") for a in answers if a.get("headRevisionId")])
        sums = [v.get("md5Checksum") for v in versions]
        both_landed += all(probe.md5(edit) in sums for edit in edits)
        for i in range(2):
            named_id, said = answers[i].get("headRevisionId"), answers[i].get("md5Checksum")
            # The id and the content of one answer are of one version.
            one_version += named_id is not None and content_of(versions, named_id) == said
            own_version += named_id is not None and content_of(versions, named_id) == probe.md5(edits[i])
            named_the_other += named_id is not None and content_of(versions, named_id) == probe.md5(edits[1 - i])
        head = look(doc["id"])
        head_ok += head.get("headRevisionId") is not None and content_of(versions, head["headRevisionId"]) == head.get("md5Checksum")
    # An answer that names the version of the other writer is no fault
    # when it gives the content of that version too: the engine is told
    # what the object holds.
    holds = one_version == 2 * rounds and head_ok == rounds
    out("two_writers", rounds=rounds, both_writes_listed=both_landed, answers=2 * rounds,
        the_id_and_the_content_of_an_answer_are_one_version=one_version, an_answer_named_the_version_of_its_writer=own_version,
        an_answer_named_the_version_of_the_other_writer=named_the_other, a_look_named_the_version_under_the_name=head_ok, holds=holds)
    return holds


def ids_base_again(root):
    doc = probe.create(root, "base-again.txt", b"the base\n")
    base = look(doc["id"])
    own = write(doc["id"], b"an edit\n", tag="probe-edit")
    back = write(doc["id"], b"the base\n")
    versions = listed_with(doc["id"], [base.get("headRevisionId"), own.get("headRevisionId"), back.get("headRevisionId")])
    now = look(doc["id"])
    three = len({base.get("headRevisionId"), own.get("headRevisionId"), back.get("headRevisionId")}) == 3
    holds = (three and content_of(versions, base["headRevisionId"]) == content_of(versions, back["headRevisionId"]) == probe.md5(b"the base\n")
             and now.get("headRevisionId") == back.get("headRevisionId"))
    out("base_again", versions_listed=len(versions), the_content_of_the_base_written_again_is_another_version=three,
        the_look_names_the_later_one=now.get("headRevisionId") == back.get("headRevisionId"),
        the_tag_of_the_edit_is_still_there=(now.get("appProperties") or {}).get("vaporOpId") == "probe-edit", holds=holds)
    return holds


def ids(path, rounds):
    parent = probe.find(path)
    root = probe.js("POST", f"{API}/files?fields=id,name", {"name": f"versions-{int(time.time())}", "mimeType": probe.FOLDER, "parents": [parent["id"]]})
    try:
        results = [ids_one_writer(root["id"], rounds), ids_resumable(root["id"]), ids_two_writers(root["id"], rounds), ids_base_again(root["id"])]
    finally:
        probe.js("PATCH", f"{API}/files/{root['id']}?fields=id,trashed", {"trashed": True})
    print(f"{sum(results)} of {len(results)} facts hold", flush=True)
    sys.exit(0 if all(results) else 1)


# ---------------------------------------------------------------------
# run: the cases with an installed Vapor
# ---------------------------------------------------------------------

LOST_CASES = ("lost", "lost-back")
CASES = ("return", "back", "tagged", "late") + LOST_CASES

def the_check_of(file_id):
    """The record of the check that the device owes for an overwrite
    of the file, from its state database, or None."""
    for (value,) in vt.db_rows(OWED, db=DB_DEFAULT):
        try:
            record = json.loads(value or "")
        except ValueError:
            continue
        check = record.get("replacedCheck") if isinstance(record, dict) else None
        if check and check.get("fileId") == file_id:
            return check
    return None


def stop_with_the_check_stored(file_id, pid, timeout=180):
    """Stops the daemon the moment the record of the check holds the id
    of the version that the upload wrote. Returns the record and
    whether a record with no such id was seen."""
    deadline, without_the_id = time.time() + timeout, False
    while time.time() < deadline:
        check = the_check_of(file_id)
        if check and check.get("ownRevisionId"):
            os.kill(pid, signal.SIGSTOP)
            # A check that ended first took its record with it.
            still = the_check_of(file_id)
            if still and still.get("ownRevisionId"):
                return still, without_the_id
            os.kill(pid, signal.SIGCONT)
            return None, without_the_id
        # A record from before the commit has the time of the last look.
        without_the_id = without_the_id or bool(check and not check.get("lookedAtMs"))
        time.sleep(0.01)
    return None, without_the_id


def supervisor_pid():
    """The process that restarts the daemon, or None."""
    try:
        found = subprocess.run(["pgrep", "-f", "service check --loop"], capture_output=True, text=True).stdout.split()
        return int(found[0]) if found else None
    except (ValueError, OSError):
        return None


def signal_to(pid, what):
    """Whether the process was there to take the signal."""
    try:
        os.kill(pid, what)
        return True
    except OSError:
        return False


def wait_until(ms):
    """Until the clock of this guest is past `ms`."""
    while time.time() * 1000 < ms:
        time.sleep(0.2)


def of_the_moment(at_ms, own_ms, took_ms):
    return at_ms + 2 * took_ms + SLACK_BEFORE_MS >= own_ms and at_ms <= own_ms + took_ms + SLACK_AFTER_MS


def other_writes(case, file_id, own_ms, took_ms, base, ours, theirs):
    """The writes of the case. Returns the id of the version that must
    be kept as a copy (None for the version of the upload), the ids of
    the versions that must count as writes of the moment, and what the
    name must hold at the end."""
    other_tag = "other-device-" + os.urandom(4).hex()
    if case == "return":
        first = write(file_id, theirs, tag=other_tag, at_ms=own_ms - 200)
        wait_until(own_ms + took_ms + SLACK_AFTER_MS + 4000)
        between = write(file_id, b"the next save of the other device\n", tag=other_tag)
        between_ms = probe.stamp_ms(between) or int(time.time() * 1000)
        # The later version with the content of the upload must be far
        # from every write so far: a check that takes it for the upload
        # then finds no write in its moment.
        wait_until(between_ms + 2 * took_ms + SLACK_BEFORE_MS + 8000)
        write(file_id, ours, tag=other_tag)
        return first["headRevisionId"], [first["headRevisionId"]], ours
    if case in ("back", "tagged"):
        back = write(file_id, base, tag=other_tag if case == "tagged" else None, at_ms=own_ms + 300)
        return None, [back["headRevisionId"]], base
    if case == "late":
        first = write(file_id, theirs, tag=other_tag, at_ms=own_ms + 200)
        wait_until(own_ms + took_ms + SLACK_AFTER_MS + 4000)
        write(file_id, theirs, tag=other_tag)
        return None, [first["headRevisionId"]], theirs
    raise ValueError(case)


def one_round(case, n, sub, folder_id, timeout):
    name = f"{case}_{n:02d}.txt"
    base = f"{sub}/{name}: the base\n".encode()
    ours = f"{sub}/{name}: the edit of this device\n".encode()
    theirs = f"{sub}/{name}: the edit of another device, longer\n".encode()
    report = {"case": case, "file": name}

    def done(**what):
        report.update(what)
        print(json.dumps(report, ensure_ascii=False), flush=True)
        return report

    w(os.path.join(A, sub, name), base)
    deadline = time.time() + 600
    while time.time() < deadline:
        objects = named(folder_id, name)
        if objects and objects[0].get("md5Checksum") == probe.md5(base) and r(os.path.join(B, sub, name)) == base:
            break
        time.sleep(1)
    else:
        return done(counted=False, why="the first version did not reach Drive and the other folder")
    file_id = objects[0]["id"]
    base_id = look(file_id).get("headRevisionId")
    pid = vt.daemon_pid()
    if pid is None:
        return done(counted=False, why="no vapord runs")

    w(os.path.join(A, sub, name), ours)
    check, without_the_id = stop_with_the_check_stored(file_id, pid)
    if check is None:
        if without_the_id:
            return done(counted=True, passed=False, why="the record of the check never held the id of the version of the upload")
        return done(counted=False, why="the check ended before the daemon stopped, or no record came")
    # A stopped daemon does not answer, and the supervisor would kill
    # it in the middle of the case.
    keeper = supervisor_pid()
    if keeper is not None:
        signal_to(keeper, signal.SIGSTOP)
    fault, times_are_right = None, False
    try:
        versions = listed_with(file_id, [check.get("baseRevisionId"), check["ownRevisionId"]])
        own = next((v for v in versions if v["id"] == check["ownRevisionId"]), None)
        ids_are_real = (check.get("baseRevisionId") == base_id and content_of(versions, base_id) == probe.md5(base)
                        and own is not None and own.get("md5Checksum") == probe.md5(ours))
        report.update(the_record_names_the_two_versions_of_the_upload=ids_are_real, commit_took_ms=check.get("commitTookMs"))
        if not ids_are_real:
            fault = "the ids of the record are not the versions that Drive lists for the base and the upload"
        else:
            own_ms, took_ms = probe.stamp_ms(own), int(check.get("commitTookMs") or 0)
            kept_id, moment_ids, at_the_name = other_writes(case, file_id, own_ms, took_ms, base, ours, theirs)
            versions = listed_with(file_id, moment_ids)
            who = {base_id: "base", check["ownRevisionId"]: "upload"}
            report["versions"] = [[who.get(v["id"], "other"), (v.get("modifiedTime") or "")[11:]] for v in versions]
            # The writes of the moment are inside it by their times, and
            # every other write is outside.
            times_are_right = all(of_the_moment(probe.stamp_ms(v), own_ms, took_ms) == (v["id"] in moment_ids)
                                  for v in versions if v["id"] not in who)
            report["the_name_holds_the_last_write"] = look(file_id).get("md5Checksum") == probe.md5(at_the_name)
    except RuntimeError as error:
        fault = f"a request of the script failed: {str(error)[:200]}"
    finally:
        # A stopped process takes no other signal.
        was_there = signal_to(pid, signal.SIGKILL)
        if keeper is not None:
            signal_to(keeper, signal.SIGCONT)
    came_back = wait_for_a_daemon()
    if not was_there:
        return done(counted=False, why="the stopped daemon was gone before the kill, so another daemon ran the check too soon")
    if fault:
        return done(counted=True, passed=False, why=fault)
    if not times_are_right:
        return done(counted=False, why="Drive did not give the writes of the script the times that the case needs")
    if not came_back:
        return done(counted=True, passed=False, why="no daemon came back after the kill")

    kept = next(v for v in versions if v["id"] == (kept_id or check["ownRevisionId"]))
    kept_content = theirs if kept_id else ours
    stem, ext = os.path.splitext(name)
    copy = f"{stem}~conflict-replaced-{probe.stamp_ms(kept)}{ext}"
    report["copy"] = copy
    began, deadline, in_the_cloud = time.time(), time.time() + timeout, False
    while time.time() < deadline:
        objects = named(folder_id, copy)
        in_the_cloud = bool(objects) and objects[0].get("md5Checksum") == probe.md5(kept_content)
        on_devices = all(r(os.path.join(root, sub, copy)) == kept_content and r(os.path.join(root, sub, name)) == at_the_name for root in (A, B))
        if in_the_cloud and on_devices:
            break
        time.sleep(2)
    else:
        on_devices = False
    stem_of_copies = f"{stem}~conflict-"
    others = sorted(f["name"] for f in children(folder_id) if f["name"].startswith(stem_of_copies) and f["name"] != copy)
    still_owed = the_check_of(file_id) is not None
    return done(counted=True, passed=in_the_cloud and on_devices and not others,
                the_copy_is_in_the_cloud_with_the_content_of_the_version=in_the_cloud,
                both_folders_hold_the_copy_and_the_name_holds_the_last_write=on_devices,
                other_copies=others, the_check_is_still_owed=still_owed, seconds=round(time.time() - began))


UPLOAD_RECORDS = "SELECT value FROM state_entries WHERE key >= 'upload.unrecorded.' AND key < 'upload.unrecorded/'"


def the_upload_record_of(sub, name):
    """The newest upload of the record of the file and the time when
    the daemon recorded it, from the state database, or None. A line of
    the record is `<op-id> <hash> <milliseconds>`."""
    for (value,) in vt.db_rows(UPLOAD_RECORDS, db=DB_DEFAULT):
        lines = (value or "").split("\n")
        if not lines[0].endswith(f"/{sub}/{name}") or len(lines) < 2:
            continue
        fields = lines[1].split(" ")
        if len(fields) == 3 and fields[2].isdigit():
            return {"opId": fields[0], "sent": fields[1], "atMs": int(fields[2])}
    return None


def lost_round(case, n, sub, folder_id, timeout):
    """A write that landed in a daemon that stopped before it stored
    the outcome, and that another writer wrote over before the next
    start. The script stops the daemon in its upload, the moment the
    record of the upload is in the state database, and writes in its
    place: first the write that the upload replaces unseen, then the
    content of the upload with its op-id, then the later write."""
    name = f"{case}_{n:02d}.bin"
    base = f"{sub}/{name}: the base\n".encode()
    # Larger than one request, so the upload of the daemon is still at
    # work when it stops; the write of the moment is too, so its copy
    # moves in chunks.
    ours = os.urandom(24 << 20)
    theirs = os.urandom(18 << 20)
    later = f"{sub}/{name}: a later save of the other device\n".encode()
    report = {"case": case, "file": name}

    def done(**what):
        report.update(what)
        print(json.dumps(report, ensure_ascii=False), flush=True)
        return report

    w(os.path.join(A, sub, name), base)
    deadline = time.time() + 600
    while time.time() < deadline:
        objects = named(folder_id, name)
        if objects and objects[0].get("md5Checksum") == probe.md5(base) and r(os.path.join(B, sub, name)) == base:
            break
        time.sleep(1)
    else:
        return done(counted=False, why="the first version did not reach Drive and the other folder")
    file_id = objects[0]["id"]
    pid = vt.daemon_pid()
    if pid is None:
        return done(counted=False, why="no vapord runs")
    if the_upload_record_of(sub, name) is not None:
        return done(counted=False, why="the first version still had a record of its upload")

    w(os.path.join(A, sub, name), ours)
    record, deadline = None, time.time() + 180
    while record is None and time.time() < deadline:
        record = the_upload_record_of(sub, name)
        if record is None:
            time.sleep(0.005)
    if record is None:
        return done(counted=False, why="no record of the upload came")
    signal_to(pid, signal.SIGSTOP)
    keeper = supervisor_pid()
    if keeper is not None:
        signal_to(keeper, signal.SIGSTOP)
    fault, skipped, landed, kept_ms, own_kept_ms = None, None, False, None, None
    try:
        # A stopped process takes no other signal.
        if not signal_to(pid, signal.SIGKILL):
            skipped = "the daemon was gone before the kill"
        # The last chunk can be on its way when the daemon stops.
        time.sleep(5)
        landed = not skipped and look(file_id).get("md5Checksum") == probe.md5(ours)
        if not skipped and not landed and the_check_of(file_id) is not None:
            # The daemon reached the commit and stored its check: the
            # round would test that check, not the record.
            skipped = "the daemon stored a check of the upload before it stopped"
        if not skipped and not landed:
            report["record_holds_the_md5_of_the_upload"] = record["sent"] == probe.md5(ours)
            other_tag = "other-device-" + os.urandom(4).hex()
            _, first = probe.resumable("PATCH", f"{UPLOAD}/files/{file_id}?uploadType=resumable&fields={FIELDS}",
                                       {"appProperties": {"vaporOpId": other_tag}}, theirs, 8 << 20)
            _, own = probe.resumable("PATCH", f"{UPLOAD}/files/{file_id}?uploadType=resumable&fields={FIELDS}",
                                     {"appProperties": {"vaporOpId": record["opId"]}}, ours, 8 << 20)
            own_ms = probe.stamp_ms(own) or int(time.time() * 1000)
            # The later write is outside the moment of the upload: the
            # commit of a write with no stored outcome counts from the
            # time of its record.
            took_ms = max(10_000, own_ms - record["atMs"] + 3_000)
            wait_until(own_ms + took_ms + SLACK_AFTER_MS + 5_000)
            if case == "lost":
                write(file_id, later, tag=other_tag)
            else:
                # A program that keeps the tag puts the base back.
                write(file_id, base)
            versions = listed_with(file_id, [first.get("headRevisionId"), own.get("headRevisionId")])

            def stamp_of(revision_id):
                listed = next((v for v in versions if v["id"] == revision_id), None)
                return probe.stamp_ms(listed) if listed else None

            kept_ms, own_kept_ms = stamp_of(first.get("headRevisionId")), stamp_of(own.get("headRevisionId"))
            who = {first.get("headRevisionId"): "replaced unseen", own.get("headRevisionId"): "lost upload"}
            report["versions"] = [[who.get(v["id"], "other"), (v.get("modifiedTime") or "")[11:]] for v in versions]
            if kept_ms is None or own_kept_ms is None:
                fault = "the list of the versions does not hold the write that the upload replaced and the lost upload"
    except RuntimeError as error:
        fault = f"a request of the script failed: {str(error)[:200]}"
    finally:
        if keeper is not None:
            signal_to(keeper, signal.SIGCONT)
    came_back = wait_for_a_daemon()
    if skipped:
        return done(counted=False, why=skipped)
    if landed:
        return done(counted=False, why="the upload of the daemon landed before it stopped")
    if fault:
        return done(counted=True, passed=False, why=fault)
    if not came_back:
        return done(counted=True, passed=False, why="no daemon came back after the kill")

    # The later write holds the name, so the check keeps each write of
    # the moment and the version of the upload: the write of the other
    # device, and the lost upload, which the later write replaced.
    stem, ext = os.path.splitext(name)
    copies = {
        f"{stem}~conflict-replaced-{kept_ms}{ext}": theirs,
        f"{stem}~conflict-replaced-{own_kept_ms}{ext}": ours,
    }
    report["copies"] = sorted(copies)
    began, deadline, in_the_cloud, on_devices = time.time(), time.time() + timeout, False, False
    while time.time() < deadline:
        in_the_cloud = all(
            (objects := named(folder_id, copy)) and objects[0].get("md5Checksum") == probe.md5(content)
            for copy, content in copies.items())
        on_devices = all(r(os.path.join(root, sub, copy)) == content
                         for copy, content in copies.items() for root in (A, B))
        if in_the_cloud and on_devices:
            break
        time.sleep(2)
    # A keep-both copy of the edit of this device is not a copy of a
    # replaced version: only a third one of those is a fault.
    others = sorted(f["name"] for f in children(folder_id)
                    if f["name"].startswith(f"{stem}~conflict-replaced-") and f["name"] not in copies)
    return done(counted=True, passed=in_the_cloud and on_devices and not others,
                the_copies_are_in_the_cloud_with_the_content_of_their_versions=in_the_cloud,
                both_folders_hold_the_copies=on_devices, other_copies_of_a_replaced_version=others,
                the_check_is_still_owed=the_check_of(file_id) is not None, seconds=round(time.time() - began))


def run(path, rounds, only, timeout):
    if vt.daemon_pid() is None:
        sys.exit("drive_versions: no vapord runs")
    if not os.path.exists(DB_DEFAULT):
        sys.exit(f"drive_versions: no state database of the profile default at {DB_DEFAULT}")
    sub = f"t-versions-{int(time.time())}"
    start_ms = int(time.time() * 1000)
    root = probe.find(path)
    # A first file, so that the folder is in Drive before the first round.
    w(os.path.join(A, sub, "first.txt"), f"{sub}/first.txt\n")
    if wait_equal(sub, 900, expect=["first.txt"]) is None:
        sys.exit("drive_versions: the first file did not reach the other folder")
    folder_id = named(root["id"], sub)[0]["id"]

    verdict = {"folder": sub}
    failed = False
    for case in [c for c in CASES if only in (None, c)]:
        counted, passed, tries = 0, 0, 0
        # A round that tested nothing is made again, a few times.
        while counted < rounds and tries < rounds + 3:
            play = lost_round if case in LOST_CASES else one_round
            report = play(case, tries, sub, folder_id, timeout)
            tries += 1
            counted += bool(report.get("counted"))
            passed += bool(report.get("passed"))
        verdict[case] = {"rounds": counted, "passed": passed, "not_counted": tries - counted}
        failed = failed or counted == 0 or passed != counted
    verdict["crash_loop_pauses_acknowledged"] = PAUSES["acknowledged"]
    print("verdict:", json.dumps(verdict, ensure_ascii=False), flush=True)
    print("log:", json.dumps(vt.logscan(start_ms), ensure_ascii=False)[:2500], flush=True)
    sys.exit(1 if failed else 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["ids", "run"])
    ap.add_argument("path")
    ap.add_argument("count", type=int, nargs="?", default=None)
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--only", choices=CASES, default=None)
    ap.add_argument("--timeout", type=int, default=600, help="seconds that a round waits for its copy")
    a = ap.parse_args()
    probe.refresh(json.loads(sys.stdin.read()))
    if a.action == "ids":
        ids(a.path, a.count or 12)
    else:
        run(a.path, a.rounds, a.only, a.timeout)


if __name__ == "__main__":
    main()
