#!/bin/bash
# in-guest: runs a shell script in the manual guest of this checkout, as
# the user of the guest, with the tools' environment. Runs on the host.
#
#   in-guest.sh 'python3 "$R/tools/vt.py" st'
#   VT_PROFILE=fs in-guest.sh '...'      judge one profile of several
#   GUEST=<name> in-guest.sh '...'       when two manual guests run
#   ... | STDIN=1 in-guest.sh '...'      give the command the host's stdin
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
# The harness names a guest `vapor-vm-<tag>-manual...`, and the tag is
# the first four bytes of the SHA-256 of the checkout's path.
TAG="$(printf '%s' "$ROOT" | shasum -a 256 | cut -c1-8)"
if [ -z "${GUEST-}" ]; then
  # The names come from the directory of Tart's store. `tart list` opens
  # the disk of every guest, and a guest cannot start in that moment.
  COUNT=0
  for GUEST_PATH in "${TART_HOME:-$HOME/.tart}/vms/vapor-vm-$TAG-manual"*; do
    [ -d "$GUEST_PATH" ] || continue
    GUEST="${GUEST_PATH##*/}"
    COUNT=$((COUNT + 1))
  done
  if [ "$COUNT" -ne 1 ]; then
    echo "in-guest: this checkout has $COUNT manual guests; start one, or name one with GUEST=" >&2
    exit 1
  fi
fi
PROFILE="${VT_PROFILE-}"
# A secret goes to a command of the guest on its stdin, never in its
# arguments.
STDIN_FLAG=()
[ -n "${STDIN-}" ] && STDIN_FLAG=(-i)
exec tart exec ${STDIN_FLAG[@]+"${STDIN_FLAG[@]}"} "$GUEST" /bin/zsh -c "export PATH=/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin; export R='/Volumes/My Shared Files/results'; export VT_PROFILE='$PROFILE'; [ -n \"\$VT_PROFILE\" ] && export VT_DB=\$HOME/.vapor/state/profiles/\$VT_PROFILE/vapor.sqlite; $*"
