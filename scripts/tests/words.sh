#!/usr/bin/env bash
# The check for private words (scripts/words.sh), and the pre-push hook
# that runs it: what each push would publish is looked at, and no word of
# the list is in the output.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# Git tells a hook that runs this test which repository it is in. The
# names are the ones of version.sh.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "${TEST_ROOT:?}"' EXIT

# A repository of the case with the real hook and the real script, one
# commit that is already public, and a list. Sets `here` and `out`.
prepare() {
  here="$TEST_ROOT/$1"
  out="$here.out"
  mkdir -p "$here/scripts" "$here.home"
  cp "$ROOT_DIR/scripts/hooks.sh" "$ROOT_DIR/scripts/words.sh" "$here/scripts/"
  export HOME="$here.home" VAPOR_PRIVATE_WORDS="$here.list"
  printf '# invented\nplum-harbor\n\nQuiet Lantern\nibis\ncafé verde\nsam@example.org\n' >"$here.list"
  git init --quiet --bare "$here.git"
  git init --quiet --initial-branch=main "$here"
  cd "$here"
  echo "ibis was here before the list" >old.txt
  git add -A
  git commit --quiet -m first
  git remote add origin "$here.git"
  git push --quiet origin HEAD:refs/heads/main
  scripts/hooks.sh install >"$out"
  # The cases are about the push.
  mv .git/hooks/pre-commit "$here.pre-commit"
  git switch --quiet -c work
  # The settings of a person do not change what the script reads.
  git config diff.noprefix true
  git config color.ui always
  git config core.quotePath true
}

commit() {
  git add -A
  git commit --quiet -m "${1:-work}"
}

# The words of the list in any form that a case uses.
says_no_word() {
  ! grep -qiE 'plum|harbor|lantern|ibis|caf|sam@' "$out" || fail "the output holds a word: $(cat "$out")"
}

is_pushed() {
  git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "the push was refused: $(cat "$out")"
  says_no_word
}

# is_refused <place>...: the push names each of these places and changes
# nothing.
is_refused() {
  local place
  ! git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "the push went through: $(cat "$out")"
  ! git --git-dir="$here.git" rev-parse --verify --quiet refs/heads/work >/dev/null || fail "the branch is there"
  for place in "$@"; do
    grep -qF "a private word is in $place" "$out" || fail "not named: $place, in: $(cat "$out")"
  done
  [[ "$(grep -c 'a private word is in' "$out")" == $# ]] || fail "want $# places: $(cat "$out")"
  says_no_word
}

case_a_push_with_no_private_word_goes_through() {
  prepare clean
  # Parts of longer words, a line that goes, and one that was public.
  printf 'ibises and a lantern\n' >new.txt
  echo "another line" >>old.txt
  commit
  git rm --quiet old.txt
  commit
  is_pushed
  grep -q 'no private word (new commits: 2)' "$out" || fail "$(cat "$out")"
}

case_each_place_of_a_commit_is_looked_at() {
  prepare places
  mkdir b
  printf 'one\ntwo\nthe PLUM-HARBOR folder\n' >b/added.txt
  # These lines look like the lines of a diff.
  printf '%s\n' '++ an ibis' '@@ -1 +1,9 @@ an ibis' >diff.txt
  echo "another ibis" >>old.txt
  commit
  is_refused "b/added.txt, line 3, in commit" "diff.txt, line 1, in commit" "diff.txt, line 2, in commit" \
    "old.txt, line 2, in commit"
  grep -q 'line 2 of the list' "$out" || fail "$(cat "$out")"

  prepare message
  echo new >new.txt
  commit $'work\n\nabout the quiet lantern'
  is_refused "the message of commit $(git rev-parse --short=12 HEAD), line 3"

  prepare author
  echo new >new.txt
  GIT_AUTHOR_EMAIL=sam@example.org commit
  is_refused "the author or the committer of commit"

  # The name of a file, and a word in such a file.
  prepare name
  mkdir ibis
  echo "an ibis" >ibis/a.txt
  commit
  is_refused "the name of a file of commit" "a file whose name holds one, line 1, in commit"

  prepare picture
  printf 'P\0\1\2 plum-harbor \0\377' >picture.png
  commit
  is_refused "picture.png, line 1, in commit"
}

# Each commit of a push is public, and stays public.
case_a_word_that_a_later_commit_takes_out_is_found() {
  prepare later
  echo plum-harbor >new.txt
  commit
  echo gone >new.txt
  commit
  is_refused "new.txt, line 1, in commit $(git rev-parse --short=12 HEAD~1)"
}

case_the_names_of_a_push_are_looked_at() {
  prepare names
  echo new >new.txt
  commit
  ! git push origin HEAD:refs/heads/plum-harbor >"$out" 2>&1 || fail "the branch went through"
  grep -q 'the name of the branch or the tag' "$out" || fail "$(cat "$out")"
  # Git itself prints the name of the branch that it was told to push.
  grep '^\[words\]' "$out" >"$out.ours"
  mv "$out.ours" "$out"
  says_no_word
  git tag -a v1 -m "for the ibis"
  ! git push origin v1 >"$out" 2>&1 || fail "the tag went through"
  grep -q 'the message of the tag, line' "$out" || fail "$(cat "$out")"
  is_pushed
  git push origin :refs/heads/work >"$out" 2>&1 || fail "a removal is refused: $(cat "$out")"
}

# An accent as two characters, as macOS writes a name, and what stands
# next to a word.
case_a_word_counts_in_each_form() {
  prepare forms
  printf 'Cafe\xcc\x81 Verde\n' >accent.txt
  printf 'xibis ibisx\n(ibis)\nibis_2\n' >next.txt
  commit
  is_refused "accent.txt, line 1" "next.txt, line 2" "next.txt, line 3"
}

case_a_file_is_looked_at_before_it_goes_up() {
  prepare text
  printf 'fine\n' >"$here.fine"
  printf 'fine\nthe quiet lantern\n' >"$here.text"
  scripts/words.sh file "$here.fine" >"$out" 2>&1 || fail "$(cat "$out")"
  ! scripts/words.sh file "$here.fine" "$here.text" >"$out" 2>&1 || fail "the text passes"
  grep -qF "$here.text, line 2 (line 4 of the list)" "$out" || fail "$(cat "$out")"
  says_no_word
  ! scripts/words.sh file - <"$here.text" >"$out" 2>&1 || fail "stdin passes"
  ! scripts/words.sh file "$here.none" >"$out" 2>&1 || fail "a file that is not there passes"
  ! scripts/words.sh file >"$out" 2>&1 || fail "no file passes"
}

case_with_no_list_the_push_goes_and_says_so() {
  prepare no-list
  mv "$here.list" "$here.kept"
  echo plum-harbor >new.txt
  commit
  git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "the push was refused: $(cat "$out")"
  [[ "$(grep -c '^\[words\]' "$out")" == 1 ]] || fail "not one line: $(cat "$out")"
  grep -q 'no list of private words' "$out" || fail "$(cat "$out")"
  # The list that no variable names.
  unset VAPOR_PRIVATE_WORDS
  mkdir -p "$HOME/.config/vapor"
  echo ibis >"$HOME/.config/vapor/private-words.txt"
  echo ibis >again.txt
  commit
  ! git push origin HEAD:refs/heads/second >"$out" 2>&1 || fail "the default list is not read: $(cat "$out")"
}

# A list that is there and says nothing is a fault, and no pass.
case_a_list_that_cannot_be_read_stops_the_push() {
  prepare broken
  echo new >new.txt
  commit
  printf '# nothing\n\n' >"$here.list"
  ! git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "an empty list passes"
  grep -q 'the list of private words is empty' "$out" || fail "$(cat "$out")"
  mkdir "$here.folder"
  ! VAPOR_PRIVATE_WORDS="$here.folder" git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "a folder passes"
  grep -q 'cannot be read' "$out" || fail "$(cat "$out")"
}

case_the_hooks_are_installed_and_removed() {
  local hooks
  prepare hooks
  hooks="$here/.git/hooks"
  scripts/hooks.sh install >"$out"
  [[ -x "$hooks/pre-commit" && -x "$hooks/pre-push" ]] || fail "$(ls -l "$hooks")"
  scripts/hooks.sh uninstall >"$out"
  [[ ! -e "$hooks/pre-commit" && ! -e "$hooks/pre-push" ]] || fail "$(ls -l "$hooks")"
  # A hook of somebody else stays.
  echo theirs >"$hooks/pre-push"
  scripts/hooks.sh uninstall >"$out"
  [[ "$(cat "$hooks/pre-push")" == theirs ]] || fail "it is gone"
  scripts/hooks.sh install >"$out"
  [[ "$(cat "$hooks/pre-push.bak")" == theirs ]] || fail "it was not kept"
  # With a second one there is no place to keep it, and nothing changes.
  echo second >"$hooks/pre-push"
  echo mine >"$hooks/pre-commit"
  ! scripts/hooks.sh install >"$out" || fail "a second one is lost"
  [[ "$(cat "$hooks/pre-push" "$hooks/pre-commit")" == $'second\nmine' ]] || fail "a refusal changed something"
}

# The worktrees of a clone share the hook.
case_an_older_branch_has_no_check() {
  prepare older
  git rm --quiet scripts/words.sh 2>/dev/null || mv scripts/words.sh "$here.words"
  echo plum-harbor >new.txt
  commit
  git push origin HEAD:refs/heads/work >"$out" 2>&1 || fail "the push was refused: $(cat "$out")"
  grep -q 'this branch has no scripts/words.sh' "$out" || fail "$(cat "$out")"
}

cases=(
  case_a_push_with_no_private_word_goes_through
  case_each_place_of_a_commit_is_looked_at
  case_a_word_that_a_later_commit_takes_out_is_found
  case_the_names_of_a_push_are_looked_at
  case_a_word_counts_in_each_form
  case_a_file_is_looked_at_before_it_goes_up
  case_with_no_list_the_push_goes_and_says_so
  case_a_list_that_cannot_be_read_stops_the_push
  case_the_hooks_are_installed_and_removed
  case_an_older_branch_has_no_check
)
run_cases words "$TEST_ROOT" "${cases[@]}"
echo "[words-test] OK"
