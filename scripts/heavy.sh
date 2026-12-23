# shellcheck shell=bash
# Sourced by every script that compiles, tests, or drives a guest. On a
# contributor's machine one build job runs next to one guest run, and a
# job that takes both lanes runs alone (AGENTS.md §8.4). While no guest
# run needs its lane, a second build job, of another checkout, runs in
# it. This file holds that rule: a job takes the lock of each of its
# lanes, runs, and gives them back. The next job of a lane waits, whatever
# checkout it runs in.
#
#   vapor_heavy_script <lanes> "${BASH_SOURCE[0]}" "$@"
#       The rest of the script is a heavy job.
#   vapor_heavy <lanes> <command> [<argument>...]
#       The command is one. It is a program, not a shell function.
#   vapor_heavy_exec <lanes> <command> [<argument>...]
#       The same, and the script ends with it, as after `exec`.
#
# <lanes> is "build", "guest", or both: "guest build".
#
# The lock is the one of the kernel on a file (flock), in the temporary
# directory that the system gives the user. It is free when the process
# that took it ends, also after a kill, so a file that stays behind
# blocks nothing. The jobs get their turn in the order in which they
# asked. The kernel does not keep that order, so a job that waits has a
# ticket. What this file says goes to stderr: the output of a script is
# its own.
#
# A script that a heavy job starts is a part of that job and does not
# wait. It knows that from its parents, never from a variable, so no
# environment turns the rule off.

# How many lanes there are. With 2, one build job runs next to one guest
# run or next to a second build job, and a job that names both lanes runs
# alone. With 1, a job of any kind runs alone.
VAPOR_HEAVY_LANES=2

VAPOR_HEAVY_SYSTEM="$(uname -s 2>/dev/null || echo unknown)"
VAPOR_HEAVY_CHECKOUT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Status 70, so that a fault inside a subshell is no answer to a question.
vapor_heavy_fail() {
  echo "[heavy] $1" >&2
  exit 70
}

# The lock is for the machine of a person. The bash of Git for Windows
# has no program that locks a file.
vapor_heavy_has_a_lock() {
  case "$VAPOR_HEAVY_SYSTEM" in
    Darwin) return 0 ;;
    Linux)
      command -v flock >/dev/null 2>&1 && return 0
      echo "[heavy] this host has no flock, so nothing keeps a second heavy job away" >&2
      ;;
  esac
  return 1
}

# The locks that a job with the lanes $1 needs, in one order, whatever the
# call says. With one lane, every job needs both, so a checkout with
# another number of lanes still keeps the rule.
vapor_heavy_order() {
  local lane
  for lane in $1; do
    case "$lane" in
      guest | build) ;;
      *) vapor_heavy_fail "no lane is named $lane" ;;
    esac
  done
  for lane in guest build; do
    if [[ "$VAPOR_HEAVY_LANES" -eq 1 || " $1 " == *" $lane "* ]]; then
      echo "$lane"
    fi
  done
}

# The same directory for every process of the user, whatever its TMPDIR
# says. Tier VM keeps its lock file there too.
vapor_heavy_directory() {
  if [[ "$VAPOR_HEAVY_SYSTEM" == "Darwin" ]]; then
    getconf DARWIN_USER_TEMP_DIR
  else
    echo /tmp
  fi
}

vapor_heavy_file() {
  local directory
  directory="$(vapor_heavy_directory)"
  echo "${directory%/}/vapor-heavy-$1-$(id -u).lock"
}

# The lock of this checkout. Two build jobs of one checkout write the same
# files, so they never run together.
vapor_heavy_checkout() {
  cksum <<<"$VAPOR_HEAVY_CHECKOUT" | cut -d ' ' -f 1
}

vapor_heavy_queue() {
  local directory
  directory="$(vapor_heavy_directory)"
  echo "${directory%/}/vapor-heavy-queue-$(id -u)"
}

# When the process $1 started. With its number this names one process: a
# number is used again after a process ended. `ps` prints the time of the
# time zone, and that of the machine can change while a job runs.
vapor_heavy_born() {
  if [[ "$VAPOR_HEAVY_SYSTEM" == "Darwin" ]]; then
    TZ=UTC LC_ALL=C ps -o lstart= -p "$1" | awk '{ $1 = $1; print }'
  else
    # In clock ticks since the start of the system. `ps` gives a time of
    # the day, which can change by a second from one call to the next.
    sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null | awk '{ print $20 }'
  fi
}

# Whether the process $1 is this shell or a parent of it, at any depth.
vapor_heavy_is_above() {
  local me
  # `$$` is the number of the script also in a subshell of it, and two
  # subshells of one script are two jobs.
  me="$(exec /bin/sh -c 'echo "$PPID"')"
  ps -axo pid=,ppid= | awk -v me="$me" -v wanted="$1" '
    { parent[$1] = $2 }
    END {
      if (!(me in parent)) exit 2
      for (pid = me; pid > 1 && !(pid in seen); pid = parent[pid]) {
        if (pid == wanted) exit 0
        seen[pid] = 1
      }
      exit 1
    }'
}

# Takes the lock on the descriptor $1. Status 1 says that another process
# has it.
vapor_heavy_try() {
  local status=0 taken=1
  if [[ "$VAPOR_HEAVY_SYSTEM" == "Darwin" ]]; then
    taken=75
    /usr/bin/lockf -s -t 0 "$1" || status=$?
  else
    flock -n "$1" || status=$?
  fi
  case "$status" in
    0) return 0 ;;
    "$taken") return 1 ;;
    *) vapor_heavy_fail "cannot lock (status $status)" ;;
  esac
}

# The lanes of the job that this shell is in, or nothing. A job is a
# parent that holds a lock. The file of a lock names the process that took
# it last. That is a parent only when the number and the start of the
# process agree, and the lock counts only when it is taken now: the file
# can still name a process that ended, and between the moment in which a
# job takes the lock and the one in which it writes its number, it names
# the job before. The lanes are those that the job asked for: a build job
# can be in the lane of the guests.
vapor_heavy_job_above() {
  local lane file lanes
  for lane in guest build; do
    if vapor_heavy_held_above "$lane"; then
      file="$(vapor_heavy_file "$lane")"
      IFS=$'\t' read -r _ _ _ _ lanes <"$file" || true
      echo "${lanes:-guest build}"
      return 0
    fi
  done
}

# Whether a parent of this shell holds the lock of the lane $1.
vapor_heavy_held_above() {
  local file pid born status=0
  file="$(vapor_heavy_file "$1")"
  [[ -s "$file" ]] || return 1
  IFS=$'\t' read -r pid born _ <"$file" || return 1
  [[ "$pid" =~ ^[0-9]+$ && -n "$born" ]] || return 1
  vapor_heavy_is_above "$pid" || status=$?
  case "$status" in
    0) ;;
    1) return 1 ;;
    # Without an answer this script could wait for its own parent.
    *) vapor_heavy_fail "cannot read the list of processes" ;;
  esac
  [[ "$(vapor_heavy_born "$pid")" == "$born" ]] || return 1
  status=0
  (exec 7<"$file" && vapor_heavy_try 7) || status=$?
  case "$status" in
    0) return 1 ;;
    1) return 0 ;;
    *) exit "$status" ;;
  esac
}

# The rule, for the line that a person reads.
vapor_heavy_rule() {
  if [[ "$VAPOR_HEAVY_LANES" -eq 1 ]]; then
    echo "one heavy job at a time on this machine"
  else
    echo "two jobs at a time on this machine, and one of them at most in a guest"
  fi
}

# The lock of the guests is on the descriptor 8 of this shell, the one of
# the builds on 9, and the one of the checkout on 6.
vapor_heavy_open() {
  local file
  file="$(vapor_heavy_file "$1")"
  (umask 077 && : >>"$file") || vapor_heavy_fail "cannot write $file"
  case "$1" in
    guest) exec 8<>"$file" ;;
    build) exec 9<>"$file" ;;
    *) exec 6<>"$file" ;;
  esac
}

# Waits for the turn of the job with the lanes in the arguments, and takes
# their locks on the descriptors that it has from the shell. A lock stays
# with them when this program ends.
#
# Each job that waits has a ticket: a file with a number and its lanes,
# which it keeps locked. A ticket that nobody locks is one of a job that
# ended. Who reads or changes the tickets has the lock of the file "gate".
#
# A job waits for each older one that needs a lane of its own. There is
# one exception. An older job for both lanes that still waits behind
# another one for its other lane lets it pass, so no lane stands idle for
# a queue. The job for both lanes gets its turn all the same: nothing
# passes it when it is the oldest one.
#
# A build job can take the lane of the guests in place of its own: the
# oldest one that waits, while no guest run waits and no job for both lanes
# is before it. It then ends with status 3.
#
# A build job also takes the lock of its checkout. One whose checkout has a
# build job that runs cannot start, so the younger ones do not wait for it.
VAPOR_HEAVY_TURN='
import fcntl, os, signal, sys, time
queue, rule, files, spare, checkout = sys.argv[1:6]
wanted = sys.argv[6:]
shell, asked, said = os.getppid(), time.time(), False
signal.signal(signal.SIGINT, signal.SIG_DFL)

def take(lock):
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False

def numbers():
    return sorted(name for name in os.listdir(queue) if name.isdigit())

def is_busy(place):
    with open(files % ("checkout-" + place), "a") as lock:
        return not take(lock)

def jobs():
    # The lanes of each job that waits: of the older ones, then of the
    # younger ones.
    older, found = [], []
    for number in numbers():
        if number == mine:
            older, found = found, []
            continue
        with open(os.path.join(queue, number), "r+") as other:
            if take(other):
                os.unlink(other.name)
                continue
            place, *lanes = other.read().split()
            if lanes != ["build"] or not is_busy(place):
                found.append(set(lanes))
    return older, found

def is_next(older):
    for place, lanes in enumerate(older):
        behind = any(job & (lanes - set(wanted)) for job in older[:place])
        if lanes & set(wanted) and not behind:
            return False
    return True

def may_use_the_lane_of_the_guests(older, younger):
    # Each older job is a build job that has the first claim, or it needs
    # the lane itself.
    return spare == "spare" and not older and {"guest"} not in younger

def take_all(lanes):
    locks = [{"guest": 8, "build": 9}[lane] for lane in lanes]
    if "build" in wanted:
        locks.append(6)
    if all([take(lock) for lock in locks]):
        return True
    for lock in locks:
        fcntl.flock(lock, fcntl.LOCK_UN)
    return False

def holder():
    for lane in wanted + (["guest"] if spare == "spare" else []):
        try:
            with open(files % lane) as record:
                pid, _, name, checkout, _ = record.read().strip().split("\t")
            os.kill(int(pid), 0)
            return "%s in %s (pid %s)" % (name, checkout, pid)
        except (OSError, ValueError):
            pass
    return "another heavy job"

os.makedirs(queue, mode=0o700, exist_ok=True)
gate = open(os.path.join(queue, "gate"), "a")
fcntl.flock(gate, fcntl.LOCK_EX)
mine = "%012d" % (int((numbers() or ["0"])[-1]) + 1)
ticket = open(os.path.join(queue, mine), "x")
take(ticket)
ticket.write(" ".join([checkout] + wanted))
ticket.flush()
status = None
while status is None:
    older, younger = jobs()
    if is_next(older) and take_all(wanted):
        status = 0
        break
    if may_use_the_lane_of_the_guests(older, younger) and take_all(["guest"]):
        status = 3
        break
    fcntl.flock(gate, fcntl.LOCK_UN)
    if not said:
        said = True
        print("[heavy] waits for %s: %s" % (holder(), rule), file=sys.stderr, flush=True)
    time.sleep(0.1)
    if os.getppid() != shell:
        sys.exit("[heavy] the script that waited ended")
    fcntl.flock(gate, fcntl.LOCK_EX)
os.unlink(ticket.name)
if said:
    print("[heavy] starts after %d s" % (time.time() - asked), file=sys.stderr)
sys.exit(status)
'

# Takes the lanes of $1, and waits for them, unless a parent holds them. A
# job that needs both keeps none while it waits, and one that has a lane
# cannot ask for the other one. So no two jobs wait for each other.
# VAPOR_HEAVY_TAKEN has the files of the locks.
vapor_heavy_take() {
  local order lane file me above checkout status=0 spare=no wanted=()
  VAPOR_HEAVY_TAKEN=()
  order="$(vapor_heavy_order "$1")" || exit $?
  for lane in $order; do
    wanted+=("$lane")
  done
  above="$(vapor_heavy_job_above)" || exit $?
  if [[ -n "$above" ]]; then
    for lane in "${wanted[@]}"; do
      [[ " $above " == *" $lane "* ]] ||
        vapor_heavy_fail "${0##*/} asks for the lane $lane inside a job of the lane $above: name both lanes where that job starts"
    done
    return 0
  fi
  if [[ "${wanted[*]}" == build ]]; then
    spare=spare
    vapor_heavy_open guest
  fi
  for lane in "${wanted[@]}"; do
    vapor_heavy_open "$lane"
  done
  checkout="$(vapor_heavy_checkout)"
  vapor_heavy_open "checkout-$checkout"

  python3 -I -c "$VAPOR_HEAVY_TURN" \
    "$(vapor_heavy_queue)" "$(vapor_heavy_rule)" "$(vapor_heavy_file %s)" "$spare" "$checkout" "${wanted[@]}" \
    || status=$?
  order="${wanted[*]}"
  case "$status" in
    0) ;;
    3) wanted=(guest) ;;
    *) exit "$status" ;;
  esac

  # A script that this job starts looks for this record, and without it
  # that script would wait for this job.
  me="$(exec /bin/sh -c 'echo "$PPID"')"
  for lane in "${wanted[@]}"; do
    file="$(vapor_heavy_file "$lane")"
    printf '%s\t%s\t%s\t%s\t%s\n' "$me" "$(vapor_heavy_born "$me")" "${0##*/}" "${VAPOR_HEAVY_CHECKOUT##*/}" "$order" >"$file" \
      || vapor_heavy_fail "cannot write $file"
    VAPOR_HEAVY_TAKEN+=("$file")
  done
}

vapor_heavy() {
  local lanes="$1" file status=0
  shift
  if ! vapor_heavy_has_a_lock; then
    "$@"
    return
  fi
  vapor_heavy_take "$lanes"

  # The job gets no descriptor of a lock. What it leaves behind (a daemon
  # of a sandbox, a manual guest, a compiler server) keeps no lock.
  "$@" 6<&- 8<&- 9<&- || status=$?

  for file in ${VAPOR_HEAVY_TAKEN[@]+"${VAPOR_HEAVY_TAKEN[@]}"}; do
    : >"$file"
  done
  exec 6<&- 8<&- 9<&-
  return "$status"
}

# The parent of a job that takes the place of its shell. It has the number
# of the process that took the lock, and it keeps the lock until the job
# ended. A shell cannot be this parent: it does not pass a signal on, and
# the harnesses clean up after one. A Ctrl-C reaches the job from the
# terminal. Python gives a child no descriptor but the first three.
#
# When a signal stops the job, the lock stays until all of the job ended. A
# shell that a signal ends leaves its compiler or its harness behind, so
# the signal goes on to what the shell had started. But who stops a job
# often signals each of its processes, and a harness takes a second signal
# as "end at once", without its cleanup. The witness tells the two apart:
# a child that does nothing. When it died, every process was signalled,
# and the parent only waits. The parent looks at the processes of the job
# every few seconds, because a shell that ended no longer says which ones
# were its own.
#
# The first argument has the names of the variables that the shell
# exports. The python3 of Xcode adds variables for a compiler, and the job
# gets none of them.
VAPOR_HEAVY_PARENT='
import os, select, signal, subprocess, sys, time

LOOKS_EVERY = 5
asked = []
wakes, wake = os.pipe()
os.set_blocking(wakes, False)
os.set_blocking(wake, False)
signal.set_wakeup_fd(wake, warn_on_full_buffer=False)
signal.signal(signal.SIGCHLD, lambda number, frame: None)
# A signal that nohup or a shell turned off stays off, for the job too.
if signal.getsignal(signal.SIGINT) != signal.SIG_IGN:
    signal.signal(signal.SIGINT, lambda number, frame: None)
for number in (signal.SIGTERM, signal.SIGHUP):
    if signal.getsignal(number) != signal.SIG_IGN:
        signal.signal(number, lambda number, frame: asked.append(number))

# Each process of the job as (number, start), with the number of its parent.
known = {}

def start_of(number, text):
    # The time that ps prints on Linux can change by a second from one call
    # to the next.
    if sys.platform != "linux":
        return text
    try:
        with open("/proc/%d/stat" % number) as stat:
            return stat.read().rpartition(")")[2].split()[19]
    except OSError:
        return ""

def look():
    job.poll()
    ps = subprocess.Popen(
        ["ps", "-axo", "pid=,ppid=,lstart="], stdout=subprocess.PIPE, text=True,
        env=dict(os.environ, TZ="UTC", LC_ALL="C"),
    )
    rows = ps.communicate()[0].splitlines()
    # A signal to every process ends this one too. No answer does not say
    # that the job ended.
    if ps.returncode != 0:
        return
    now = {}
    for row in rows:
        number, parent, text = row.split(None, 2)
        number = int(number)
        if number not in (ps.pid, witness.pid):
            now[number, start_of(number, text)] = int(parent)
    for one in [one for one in known if one not in now]:
        del known[one]
    found = True
    while found:
        above = {os.getpid()} | {number for number, start in known}
        found = {one: parent for one, parent in now.items() if parent in above and one not in known}
        known.update(found)

def new_witness():
    # It ends with its input, so with this parent.
    return subprocess.Popen(
        ["cat"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )

def wait_for_all():
    global witness
    heard, passed_on, told = 0, None, set()
    look()
    while known:
        if len(asked) > heard:
            time.sleep(1)
            heard = len(asked)
            if witness.poll() is None:
                passed_on, told = asked[-1], set()
            else:
                witness = new_witness()
        running = {number for number, start in known}
        for one, parent in known.items():
            # Its own parent comes first, and can end it in good order.
            if passed_on and parent not in running and one not in told:
                told.add(one)
                try:
                    os.kill(one[0], passed_on)
                except (ProcessLookupError, PermissionError):
                    pass
        time.sleep(0.2)
        look()

kept = set(sys.argv[1].split())
environment = {name: value for name, value in os.environ.items() if name in kept}
witness = new_witness()
job = subprocess.Popen(sys.argv[2:], close_fds=True, env=environment)
looks_again = time.time() + LOOKS_EVERY
while job.poll() is None and not asked:
    select.select([wakes], [], [], 1)
    try:
        os.read(wakes, 512)
    except BlockingIOError:
        pass
    if time.time() > looks_again:
        look()
        looks_again = time.time() + LOOKS_EVERY
# A script that ends itself after a signal gives 128 and the number.
if asked or job.returncode < 0 or job.returncode > 128:
    wait_for_all()
status = job.wait()
sys.exit(status if status >= 0 else 128 - status)
'

# Whether this shell needs no lock for the lanes $1: it is in a job that
# has them, or this host has no lock.
vapor_heavy_is_inside() {
  local order lane above
  vapor_heavy_has_a_lock || return 0
  order="$(vapor_heavy_order "$1")" || exit $?
  above="$(vapor_heavy_job_above)" || exit $?
  for lane in $order; do
    [[ " $above " == *" $lane "* ]] || return 1
  done
}

vapor_heavy_exec() {
  local lanes="$1"
  shift
  if vapor_heavy_is_inside "$lanes"; then
    exec "$@"
  fi
  vapor_heavy_take "$lanes"
  exec python3 -I -c "$VAPOR_HEAVY_PARENT" "$(compgen -e)" "$@"
}

# The script starts again from its top as the job, so it calls this
# before it does anything that must not happen two times. In that second
# run a parent holds the lanes, and the call returns.
vapor_heavy_script() {
  local lanes="$1" script="$2"
  shift 2
  if ! vapor_heavy_is_inside "$lanes"; then
    vapor_heavy_exec "$lanes" "$BASH" "$script" "$@"
  fi
}
