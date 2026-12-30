#!/usr/bin/env bash
# What a commit checks: the map from a changed file to the parts
# (scripts/parts.sh), what lint.sh and test.sh run for them, and the
# runner that puts the parts side by side (scripts/chains.sh). Nothing
# here compiles.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# Git tells a hook that runs this test which repository it is
# in. The names are the ones of version.sh.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# shellcheck source=scripts/parts.sh
source "$ROOT_DIR/scripts/parts.sh"
# The crates do not change while the test runs.
CRATES="$(vapor_crates)"
METADATA="$TEST_ROOT/metadata.json"
cargo metadata --no-deps --offline --format-version 1 --manifest-path "$ROOT_DIR/Cargo.toml" >"$METADATA" 2>/dev/null

# expect_parts <status> <file> <part>...
expect_parts() {
  local status="$1" file="$2" want got
  shift 2
  want="$(printf '%s\n' "$@" | sort -u)"
  got="$(vapor_parts_of "$status" "$file" "$CRATES" | sort -u)"
  [[ "$got" == "$want" ]] || fail "$status $file: want [$want], got [$got]"
}

case_each_file_has_its_parts() {
  expect_parts M core/daemon/src/executor.rs "crate vapor-daemon" "script parts"
  expect_parts M "core/cli/src/a name.rs" "crate vapor-cli" "script parts"
  expect_parts D core/shared/src/paths.rs "crate vapor-shared" "script parts"
  expect_parts M core/shared/src/constants.rs "crate vapor-shared" "reader vapor-daemon" "script parts"
  expect_parts M tools/fuzz/corpus/frame/a.bin "crate vapor-fuzz"
  expect_parts A core/daemon/tests/published/1.0.0-alpha.2/vapor-dir/vapor.json \
    "crate vapor-daemon" "reader vapor-lifecycle" "reader vapor-vm" app
  expect_parts M core/cli/Cargo.toml "crate vapor-cli" deny "reader vapor-notices"
  expect_parts M deny.toml deny "reader vapor-notices"
  expect_parts M docs/architecture/data-flow.md docs
  expect_parts M core/daemon/README.md docs
  expect_parts M apps/macos/Sources/Vapor/MenuBarIcon.swift app
  expect_parts M assets/locales/es.json app
  expect_parts M assets/locales/en.json app "reader vapor-vm"
  expect_parts M assets/windows/unplated/vapor-256.png "crate vapor-cli"
  expect_parts M tools/vm/driver/Sources/main.swift driver
  expect_parts M apps/macos/scripts/package.sh "script heavy" "script installer" "script package"
  expect_parts M scripts/notes.sh "script heavy" "script notes"
  expect_parts M scripts/words.sh "script heavy" "script try" "script words"
  expect_parts M scripts/try.sh "script heavy" "script try"
  expect_parts M scripts/changelog.sh "script changelog" "script heavy" "script version"
  expect_parts A .changelogs/a-change.md docs
  expect_parts M scripts/soak.sh "script heavy" "script soak"
  expect_parts M .github/workflows/soak.yml "reader vapor-e2e" "script proof" "script scope" "script soak"
  expect_parts M .github/workflows/search.yml "reader vapor-e2e" "script proof" "script scope" "script search"
  expect_parts M core/daemon/src/runtime_drive_model_tests.rs "crate vapor-daemon" "script parts" "script search"
  expect_parts M scripts/search.sh "script heavy" "script search"
  expect_parts M .github/workflows/perf.yml "reader vapor-e2e" "script proof" "script scope"
  expect_parts M scripts/fuzz.sh "script heavy" "reader vapor-fuzz"
  expect_parts M scripts/tests/version.sh "script heavy" "script parts" "script version"
  expect_parts M tools/vm/workloads/disks.sh "crate vapor-vm" "script heavy"
  # The whole repository depends on it, or no rule names it.
  local file
  for file in Cargo.toml Cargo.lock VERSION rust-toolchain.toml clippy.toml .cargo/config.toml notes.txt; do
    expect_parts A "$file" "everything $file"
  done
  expect_parts A core/new/src/lib.rs "everything core/new/src/lib.rs" "script parts"
  for file in scripts/hooks.sh scripts/lint.sh scripts/test.sh scripts/parts.sh scripts/version.sh scripts/new.sh; do
    expect_parts M "$file" "everything $file" "script heavy"
  done
}

case_with_no_list_of_crates_everything_runs() {
  local said
  mkdir -p "$TEST_ROOT/no-cargo"
  printf '#!/bin/sh\nexit 101\n' >"$TEST_ROOT/no-cargo/cargo"
  chmod +x "$TEST_ROOT/no-cargo/cargo"
  said="$(printf 'M\tcore/daemon/src/lib.rs\n' | PATH="$TEST_ROOT/no-cargo:$PATH" vapor_parts 2>/dev/null)"
  vapor_has_part everything "$said" || fail "$said"
}

# A test can read a file outside its own part, and a change of that file
# must run it.

# Each `include_str!` and its like that leaves its crate: the source, a tab,
# and the file that it reads.
files_that_a_build_includes() {
  (cd "$ROOT_DIR" && git ls-files -z -- 'core/*.rs' 'tools/*.rs' | python3 -I -c '
import os, re, sys
crates = sys.argv[1].split("\n")
for source in sys.stdin.read().split("\0")[:-1]:
    crate = next(crate for crate in crates if source.startswith(crate + "/"))
    with open(source, encoding="utf-8") as text:
        for found in re.finditer(r"include(?:_str|_bytes)?!\(\s*\"([^\"]+)\"", text.read()):
            path = os.path.normpath(os.path.join(os.path.dirname(source), found[1])).replace(os.sep, "/")
            if not path.startswith(crate + "/"):
                print(source, path, sep="\t")
' "$(cut -f 1 <<<"$CRATES")")
}

# Each source file that builds such a path when it runs is in this list,
# with one path that it reads.
readers='core/daemon/build.rs VERSION
core/lifecycle/tests/published.rs core/daemon/tests/published/1.0.0-alpha.2/vapor-dir/state/lifecycle.json
tools/e2e/src/drive.rs .github/workflows/test.yml
tools/fuzz/tests/replay.rs scripts/fuzz.sh
tools/notices/src/lib.rs deny.toml
tools/notices/tests/workspace.rs Cargo.toml
tools/notices/tests/workspace.rs core/cli/Cargo.toml
tools/vm/src/published.rs core/daemon/tests/published/1.0.0-alpha.2/folders.json
tools/vm/src/runner.rs assets/locales/en.json
tools/vm/src/scenario.rs apps/macos/Sources/VaporCore/AccessibilityID.swift'

runs_the_tests_of() {
  local source="$1" file="$2" parts crate
  crate="$(vapor_parts_of M "$source" "$CRATES" | sed -n 's/^crate //p')"
  parts="$(vapor_parts_of M "$file" "$CRATES")"
  vapor_has_part everything "$parts" || grep -qxE "(reader|crate) $crate" <<<"$parts" ||
    fail "a change of $file does not run the tests of $crate, which read it in $source. It needs a rule in scripts/parts.sh"
}

case_a_file_that_a_test_reads_runs_that_test() {
  local source file parts found listed test path included
  included="$(files_that_a_build_includes)"
  # The search sees both forms: three levels up, and two.
  grep -q '^tools/vm/src/inspecting_proxy.rs' <<<"$included" || fail "found: $included"
  grep -q '^core/daemon/src/decision_loss.rs' <<<"$included" || fail "found: $included"
  while IFS=$'\t' read -r source file; do
    runs_the_tests_of "$source" "$file"
    # The file is a part of the build, and a commit compiles only for these.
    vapor_has_part '(crate|everything)' "$(vapor_parts_of M "$file" "$CRATES")" ||
      fail "a commit of $file compiles nothing, and $source includes it"
  done <<<"$included"

  found="$(cd "$ROOT_DIR" && git grep -l -E 'CARGO_MANIFEST_DIR.*\.\.|manifest_dir\.join\("\.\.' \
    -- 'core/*.rs' 'tools/*.rs' | sort)"
  listed="$(cut -d ' ' -f 1 <<<"$readers" | sort -u)"
  [[ "$found" == "$listed" ]] ||
    fail "the sources that leave their crate changed. Give the file that they read a rule in scripts/parts.sh, and name it in this test: $(diff <(echo "$listed") <(echo "$found"))"
  while read -r source file; do
    runs_the_tests_of "$source" "$file"
  done <<<"$readers"

  # The same for the tests of the scripts.
  for test in "$ROOT_DIR"/scripts/tests/*.sh; do
    [[ "${test##*/}" != cases.sh ]] || continue
    while read -r path; do
      [[ ! -d "$ROOT_DIR/$path" ]] || path+="/package.sh"
      [[ -f "$ROOT_DIR/$path" ]] || continue
      parts="$(vapor_parts_of M "$path" "$CRATES")"
      vapor_has_part everything "$parts" || grep -qx "script $(basename "$test" .sh)" <<<"$parts" ||
        fail "a change of $path does not run ${test##*/}, which reads it"
    done <<<"$(grep -oE '\$(ROOT_DIR|0)"?/(scripts|apps)[A-Za-z0-9_./-]*' "$test" | sed -E 's#^[^/]*/##' | sort -u)"
  done
}

# A repository of the case with the real lint.sh, test.sh, and hook, and
# with stand-ins that write down what they are asked. Sets `here`.
prepare() {
  local script
  here="$TEST_ROOT/$1"
  mkdir -p "$here"/scripts/{rust,swift,tests} "$here/bin" "$here"/core/{daemon,shared,cli}/src \
    "$here/apps/macos/Sources/Vapor" "$here/assets/locales" "$here/docs"
  cp "$ROOT_DIR"/scripts/{lint,test,parts,chains}.sh "$here/scripts/"
  printf '#!/bin/sh\n' | tee "$here/scripts/titles.sh" >"$here/scripts/changelog.sh"
  echo 'vapor_heavy_script() { :; }' >"$here/scripts/heavy.sh"
  for script in rust/lint rust/format rust/test swift/lint swift/test tests/heavy tests/notes tests/package tests/parts; do
    printf '#!/usr/bin/env bash\necho "%s" $* >>"%s/log"\n[[ ! -e "%s/fails" ]] || [[ "%s" != "$(cat "%s/fails")" ]] || { echo "a broken test"; exit 7; }\n' \
      "$script" "$here" "$here" "$script" "$here" >"$here/scripts/$script.sh"
  done
  # The same system and the same crates on every host.
  printf '#!/bin/sh\necho Darwin\n' >"$here/bin/uname"
  printf '#!/bin/sh\ncat "%s"\n' "$METADATA" >"$here/bin/cargo"
  printf '#!/bin/sh\necho 12\n' >"$here/bin/getconf"
  chmod +x "$here"/bin/* "$here"/scripts/*.sh "$here"/scripts/*/*.sh
  export PATH="$here/bin:$PATH" VAPOR_DIR="$here/.vapor"
  export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
  printf '/.vapor\n/log\n/bin\n/fails\n/*.out\n' >"$here/.gitignore"
  echo '{}' >"$here/assets/locales/en.json"
  for script in core/daemon/src/lib.rs core/shared/src/lib.rs core/cli/src/lib.rs \
    apps/macos/Sources/Vapor/App.swift docs/a.md Cargo.lock; do
    echo first >"$here/$script"
  done
  git init --quiet --initial-branch=main "$here"
  cd "$here"
  git add -A
  git commit --quiet -m first
}

# What lint.sh and test.sh run for the staged files, in one line each, and
# the start of the line that says it.
expect_runs() {
  local want_lint="$1" want_tests="$2" says="${3:-the next commit changes}" got
  : >log
  scripts/lint.sh --changed >lint.out 2>&1 || fail "lint.sh gives $?: $(cat lint.out)"
  got="$(sort log | tr '\n' ',')"
  [[ "$got" == "$want_lint" ]] || fail "lint.sh runs $got"
  : >log
  scripts/test.sh --changed >test.out 2>&1 || fail "test.sh gives $?: $(cat test.out)"
  got="$(sort log | tr '\n' ',')"
  [[ "$got" == "$want_tests" ]] || fail "test.sh runs $got"
  [[ "$(grep -cF "$says" lint.out)$(grep -cF "$says" test.out)" == 11 ]] ||
    fail "no line says what runs: $(cat lint.out test.out)"
  git reset --quiet --hard
}

# The order of the letters is the one of `sort`: LC_ALL makes it one.
case_a_change_runs_its_checks() {
  export LC_ALL=C
  prepare plans

  echo second >core/daemon/src/lib.rs; git add -A
  expect_runs "rust/format check,rust/lint clippy," \
    "rust/test build,rust/test run vapor-daemon,tests/parts,"

  # Everything that uses the crate compiles, and the tests of one run.
  echo second >core/shared/src/lib.rs; git add -A
  expect_runs "rust/format check,rust/lint clippy," \
    "rust/test build,rust/test run vapor-shared,tests/parts,"

  echo second >apps/macos/Sources/Vapor/App.swift; git add -A
  expect_runs "swift/lint," "swift/test build,swift/test run,"

  echo second >docs/a.md; git add -A
  expect_runs "" ""
  grep -q 'documents only' lint.out || fail "$(cat lint.out)"

  echo '# more' >>scripts/tests/notes.sh; git add -A
  expect_runs "" "tests/heavy,tests/notes,tests/parts,"

  # A catalog that a test of a crate reads.
  echo '{"a": "b"}' >assets/locales/en.json; git add -A
  expect_runs "swift/lint," "rust/test build,rust/test run vapor-vm,swift/test build,swift/test run,"

  # A file that is gone, and one that has another name now.
  git rm --quiet core/cli/src/lib.rs
  expect_runs "rust/format check,rust/lint clippy," "rust/test build,rust/test run vapor-cli,tests/parts,"
  git mv core/cli/src/lib.rs core/daemon/src/moved.rs
  expect_runs "rust/format check,rust/lint clippy," \
    "rust/test build,rust/test run vapor-cli vapor-daemon,tests/parts,"

  # A file that no rule names, and the lock file.
  echo new >notes.txt; git add -A
  expect_runs "rust/format check,rust/lint clippy,rust/lint deny,swift/lint," \
    "rust/test build,rust/test run,swift/test build,swift/test run,tests/heavy,tests/notes,tests/package,tests/parts,"
  grep -q 'notes.txt' lint.out || fail "the reason has no name: $(cat lint.out)"
  echo second >Cargo.lock; git add -A
  expect_runs "rust/format check,rust/lint clippy,rust/lint deny,swift/lint," \
    "rust/test build,rust/test run,swift/test build,swift/test run,tests/heavy,tests/notes,tests/package,tests/parts,"
}

# Only what is staged counts, and with nothing staged each change of the
# checkout.
case_the_staged_files_decide() {
  export LC_ALL=C
  prepare staged
  echo second >core/cli/src/lib.rs; git add -A
  echo second >core/daemon/src/lib.rs
  expect_runs "rust/format check,rust/lint clippy," "rust/test build,rust/test run vapor-cli,tests/parts,"
  # The file that git does not know yet is the only change of its crate.
  echo second >core/cli/src/lib.rs
  echo new >core/shared/src/new.rs
  expect_runs "rust/format check,rust/lint clippy," "rust/test build,rust/test run vapor-cli vapor-shared,tests/parts,"
}

# With nothing staged in a clean checkout, the whole branch is checked: an
# amend after a rebase has nothing else that says what to check.
case_a_clean_checkout_checks_the_whole_branch() {
  local whole="this checks the whole branch, which changes"
  export LC_ALL=C
  prepare branch
  git update-ref refs/remotes/origin/main HEAD
  expect_runs "" "" "$whole nothing."

  git switch --quiet -c work
  echo second >core/daemon/src/lib.rs
  git commit --quiet -am work
  # `main` goes on with another crate, and the branch follows it.
  git switch --quiet main
  echo second >core/cli/src/lib.rs
  git commit --quiet -am other
  git update-ref refs/remotes/origin/main HEAD
  git switch --quiet work
  git rebase --quiet main
  expect_runs "rust/format check,rust/lint clippy," "rust/test build,rust/test run vapor-daemon,tests/parts," \
    "$whole crate vapor-daemon"
  install_the_hook
  : >log
  # A new document in the checkout is not in the commit.
  echo draft >docs/draft.md
  git commit --quiet --amend --no-edit >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs "rust/format check,rust/lint clippy,rust/test build,"
  rm docs/draft.md
  # A new fix that is staged is checked alone.
  echo second >docs/a.md
  git add docs/a.md
  expect_runs "" ""

  git switch --quiet -c documents main
  rm .git/hooks/pre-commit
  echo second >docs/a.md
  git commit --quiet -am documents
  expect_runs "" "" "$whole documents only"

  git update-ref -d refs/remotes/origin/main
  expect_runs "rust/format check,rust/lint clippy,rust/lint deny,swift/lint," \
    "rust/test build,rust/test run,swift/test build,swift/test run,tests/heavy,tests/notes,tests/package,tests/parts," \
    "$whole files of the whole repository"
}

case_with_no_option_everything_runs() {
  export LC_ALL=C
  prepare whole
  echo second >docs/a.md; git add -A
  : >log
  scripts/lint.sh >lint.out 2>&1
  scripts/test.sh >test.out 2>&1
  [[ "$(sort log | tr '\n' ',')" == "rust/format check,rust/lint clippy,rust/lint deny,rust/test build,rust/test run,swift/lint,swift/test build,swift/test run,tests/heavy,tests/notes,tests/package,tests/parts," ]] ||
    fail "$(cat log)"
  grep -qE '^\[test\] Tier 1 ran in [0-9]+s' test.out || fail "$(cat test.out)"
  # The suites, and the script tests, which CI runs in other jobs.
  : >log
  scripts/test.sh --suites >test.out 2>&1
  [[ "$(sort log | tr '\n' ',')" == "rust/test build,rust/test run,swift/test build,swift/test run," ]] || fail "$(cat log)"
  grep -qE '^\[test\] Tier 1 ran in [0-9]+s' test.out || fail "$(cat test.out)"
  : >log
  scripts/test.sh --scripts >test.out 2>&1
  [[ "$(sort log | tr '\n' ',')" == "tests/heavy,tests/notes,tests/package,tests/parts," ]] || fail "$(cat log)"
  : >log
  scripts/lint.sh docs >lint.out 2>&1
  [[ ! -s log ]] || fail "lint.sh docs runs $(cat log)"
  # The budget is one of the run.
  ! VAPOR_TEST_MAX_SECONDS=-1 scripts/test.sh >test.out 2>&1 || fail "no budget"
  grep -q 'over the -1s budget' test.out || fail "$(cat test.out)"
}

# The runner that cargo starts for each test program.
case_the_runner_starts_the_programs_of_the_named_crates() {
  local runner="$ROOT_DIR/scripts/rust/only.sh" status=0
  [[ "$(CARGO_PKG_NAME=b bash "$runner" a b -- echo "two words" x)" == "two words x" ]] || fail "b did not run"
  [[ -z "$(CARGO_PKG_NAME=c bash "$runner" a b -- echo ran)" ]] || fail "c ran"
  CARGO_PKG_NAME=a bash "$runner" a -- /bin/sh -c 'exit 7' || status=$?
  [[ "$status" == 7 ]] || fail "status $status"
}

# The tests of a change by their names: cargo gets the crates as the list
# of its runner, and the names go to the test programs.
case_a_test_runs_by_its_name() {
  local cargo_got
  here="$TEST_ROOT/by-name"
  mkdir -p "$here/scripts/rust" "$here/bin"
  cp "$ROOT_DIR/scripts/rust/test.sh" "$here/scripts/rust/"
  echo 'vapor_heavy_script() { :; }' >"$here/scripts/heavy.sh"
  printf '#!/bin/sh\n' >"$here/scripts/version.sh"
  printf '#!/bin/sh\nprintf "<%%s>" "$@" >"%s/cargo.out"\n' "$here" >"$here/bin/cargo"
  chmod +x "$here/bin/cargo" "$here/scripts/version.sh"
  export PATH="$here/bin:$PATH" VAPOR_DIR="$here/.vapor"

  bash "$here/scripts/rust/test.sh" run vapor-cli vapor-daemon -- a_name "two words" >"$here/said" 2>&1 || fail "$(cat "$here/said")"
  cargo_got="$(cat "$here/cargo.out")"
  [[ "$cargo_got" == *"only.sh', 'vapor-cli', 'vapor-daemon', '--']>"* ]] || fail "$cargo_got"
  [[ "$cargo_got" == *"<--no-fail-fast><--><a_name><two words>" ]] || fail "$cargo_got"
  # Names with no crate, and a crate with no name.
  bash "$here/scripts/rust/test.sh" run -- a_name >"$here/said" 2>&1 || fail "$(cat "$here/said")"
  cargo_got="$(cat "$here/cargo.out")"
  [[ "$cargo_got" != *only.sh* && "$cargo_got" == *"<--><a_name>" ]] || fail "$cargo_got"
  bash "$here/scripts/rust/test.sh" run vapor-cli >"$here/said" 2>&1 || fail "$(cat "$here/said")"
  cargo_got="$(cat "$here/cargo.out")"
  [[ "$cargo_got" == *"'vapor-cli', '--']>"*"<--no-fail-fast>" ]] || fail "$cargo_got"
}

# The four parts of the suites, which the macOS jobs of CI run apart.
case_the_parts_of_the_suites_are_the_whole() {
  local mode part cargo_got want
  prepare halves
  for mode in --daemon --daemon-rest --others --app; do
    : >log
    scripts/test.sh "$mode" >test.out 2>&1 || fail "$(cat test.out)"
    want="rust/test build $mode,rust/test run $mode,"
    [[ "$mode" != --app ]] || want="swift/test build,swift/test run,"
    [[ "$(LC_ALL=C sort log | tr '\n' ',')" == "$want" ]] || fail "test.sh $mode runs $(cat log)"
    # Each part keeps the limit.
    ! VAPOR_TEST_MAX_SECONDS=-1 scripts/test.sh "$mode" >test.out 2>&1 || fail "no budget for $mode"
    : >log
    scripts/test.sh "$mode" --no-run >test.out 2>&1 || fail "$(cat test.out)"
    ! grep -q " run" log || fail "test.sh $mode --no-run runs $(cat log)"
  done

  # The real script, and what cargo gets from it.
  cp "$ROOT_DIR/scripts/rust/test.sh" scripts/rust/test.sh
  printf '#!/bin/sh\n' >scripts/version.sh
  printf '#!/bin/sh\nprintf "<%%s>" "$@" >"%s/cargo.out"\n' "$here" >bin/cargo
  chmod +x scripts/version.sh bin/cargo
  for part in "--daemon <--package><vapor-daemon>" "--daemon-rest <--package><vapor-daemon>" \
    "--others <--workspace><--exclude><vapor-daemon>"; do
    bash scripts/rust/test.sh build "${part%% *}" >test.out 2>&1 || fail "$(cat test.out)"
    cargo_got="$(cat cargo.out)"
    [[ "$cargo_got" == *"Cargo.toml>${part#* }<--all-targets><--all-features><--no-run>" ]] || fail "build ${part%% *}: $cargo_got"
    # The run takes what the build made: the same targets and features.
    bash scripts/rust/test.sh run "${part%% *}" >test.out 2>&1 || fail "$(cat test.out)"
    cargo_got="$(sed -E 's/<-->.*//' cargo.out)"
    [[ "$cargo_got" == *"Cargo.toml>${part#* }<--all-targets><--all-features><--no-fail-fast>" ]] || fail "run ${part%% *}: $cargo_got"
    # A part with a name or a crate would be green with some of its tests.
    ! bash scripts/rust/test.sh run "${part%% *}" -- a_name >test.out 2>&1 || fail "${part%% *} takes a name"
    ! bash scripts/rust/test.sh run vapor-cli "${part%% *}" >test.out 2>&1 || fail "${part%% *} takes a crate"
  done
}

# The three parts of the Rust tests, with a cargo that chooses the crates, and
# a test program that chooses its tests as a real one does. Each test runs in
# one part, also one with a name of the list in a program that the list does
# not think of, and also when the list has one name or none.
case_each_rust_test_runs_in_one_part() {
  each_test_runs_in_one_part as-it-is "$(sed -n '/^REST_OF_THE_DAEMON=(/,/^)/p' "$ROOT_DIR/scripts/rust/test.sh")"
  each_test_runs_in_one_part one 'REST_OF_THE_DAEMON=(executor::)'
  each_test_runs_in_one_part none 'REST_OF_THE_DAEMON=()'
}

each_test_runs_in_one_part() {
  local part name list="$2"
  here="$TEST_ROOT/one-part-$1"
  mkdir -p "$here/scripts/rust" "$here/bin" "$here/tests"
  cp "$ROOT_DIR/scripts/rust/test.sh" "$here/scripts/rust/"
  echo 'vapor_heavy_script() { :; }' >"$here/scripts/heavy.sh"
  printf '#!/bin/sh\n' >"$here/scripts/version.sh"
  {
    # What the list names, and names that are nearly the same.
    bash -c "$list"'
      for name in ${REST_OF_THE_DAEMON[@]+"${REST_OF_THE_DAEMON[@]}"}; do echo "${name}test"; echo "${name%?}"; done'
    printf '%s\n' runtime::tests::a_test executor::tests::put_back
  } >"$here/tests/vapor-daemon.lib"
  cp "$here/tests/vapor-daemon.lib" "$here/tests/vapor-daemon.integration"
  cp "$here/tests/vapor-daemon.lib" "$here/tests/vapor-cli.lib"
  LIST="$list" python3 - "$here/scripts/rust/test.sh" <<'EDIT'
import os, re, sys
path = sys.argv[1]
text, found = re.subn(r"(?ms)^REST_OF_THE_DAEMON=\(.*?^\)", lambda _: os.environ["LIST"], open(path).read())
assert found == 1, "the list is not where the test looks for it"
open(path, "w").write(text)
EDIT
  cat >"$here/bin/cargo" <<'CARGO'
#!/usr/bin/env python3
import pathlib, subprocess, sys
args, to_the_tests = sys.argv[1:], []
if "--" in args:
    at = args.index("--")
    args, to_the_tests = args[:at], args[at + 1:]
def named(option):
    return [args[i + 1] for i, arg in enumerate(args) if arg == option]
here = pathlib.Path(__file__).parent.parent
for tests in sorted((here / "tests").iterdir()):
    crate = tests.name.split(".")[0]
    if crate in named("--package") or "--workspace" in args and crate not in named("--exclude"):
        subprocess.run([here / "bin/a-test-program", tests, *to_the_tests], check=True)
CARGO
  cat >"$here/bin/a-test-program" <<'PROGRAM'
#!/usr/bin/env python3
import pathlib, sys
tests, args, skip, only = pathlib.Path(sys.argv[1]), sys.argv[2:], [], []
while args:
    arg = args.pop(0)
    skip.append(args.pop(0)) if arg == "--skip" else only.append(arg)
for name in tests.read_text().split():
    if (not only or any(part in name for part in only)) and not any(part in name for part in skip):
        print("ran", tests.name, name)
PROGRAM
  chmod +x "$here/bin/cargo" "$here/bin/a-test-program" "$here/scripts/version.sh"
  export PATH="$here/bin:$PATH" VAPOR_DIR="$here/.vapor"
  for part in --daemon --daemon-rest --others; do
    bash "$here/scripts/rust/test.sh" run "$part" >"$here/said" 2>&1 || fail "$(cat "$here/said")"
    grep '^ran' "$here/said" >"$here/ran$part" || [[ "$part $1" == "--daemon-rest none" ]] || fail "$part ran nothing"
  done
  for name in "$here"/tests/*; do sed "s|^|ran ${name##*/} |" "$name"; done | LC_ALL=C sort >"$here/all"
  cat "$here"/ran--* | LC_ALL=C sort >"$here/both"
  diff "$here/all" "$here/both" >"$here/said" || fail "a test runs in no part, or in two: $(cat "$here/said")"
}

# The job of CI that runs them says at its end which one failed, and the
# others run all the same.
case_a_script_test_that_fails_names_itself() {
  local status=0
  prepare names
  echo tests/notes >fails
  scripts/test.sh --scripts >test.out 2>&1 || status=$?
  [[ "$status" == 1 ]] || fail "status $status: $(cat test.out)"
  [[ "$(tail -1 test.out)" == "[test] FAILED: scripts/tests/notes.sh" ]] || fail "the last line is: $(tail -1 test.out)"
  grep -q 'a broken test' test.out || fail "its output is not there: $(cat test.out)"
  grep -q 'tests/parts' log || fail "the tests after it did not run: $(cat log)"
}

# The hook of the repository, in the repository of the case.
install_the_hook() {
  awk "/^HOOK\$/ { exit } on { print } /<<'HOOK'\$/ { on = 1 }" "$ROOT_DIR/scripts/hooks.sh" >.git/hooks/pre-commit
  chmod +x .git/hooks/pre-commit
}

# What the commit before this line ran, in one line. No commit runs a test.
a_commit_runs() {
  local got
  got="$(LC_ALL=C sort log | tr '\n' ',')"
  [[ "$got" == "$1" ]] || fail "the commit runs $got: $(cat commit.out)"
}

case_a_commit_compiles_and_runs_no_test() {
  prepare no-test
  install_the_hook
  : >log
  echo second >core/shared/src/lib.rs
  git commit --quiet -am crate >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs "rust/format check,rust/lint clippy,rust/test build,"
  : >log
  echo second >apps/macos/Sources/Vapor/App.swift
  git commit --quiet -am app >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs "swift/lint,swift/test build,"
  # A script compiles to nothing.
  : >log
  echo '# more' >>scripts/tests/notes.sh
  git commit --quiet -am script >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs ""
  : >log
  echo second >Cargo.lock
  git commit --quiet -am lock >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs "rust/format check,rust/lint clippy,rust/lint deny,rust/test build,swift/lint,swift/test build,"
}

case_a_commit_that_does_not_compile_is_refused() {
  prepare refused
  install_the_hook
  echo second >core/daemon/src/lib.rs
  echo rust/test >fails
  ! git commit -am second >commit.out 2>&1 || fail "the commit is there: $(cat commit.out)"
  grep -q 'a broken test' commit.out || fail "the log of the failure is not there: $(cat commit.out)"
  [[ "$(git log -1 --format=%s)" == first ]] || fail "the commit is there"
  rm fails
  git commit --quiet -am second >commit.out 2>&1 || fail "$(cat commit.out)"
  # A commit of a document runs neither stack.
  : >log
  echo second >docs/a.md
  git commit --quiet -am third >commit.out 2>&1 || fail "$(cat commit.out)"
  [[ ! -s log ]] || fail "it runs $(cat log)"
}

# A commit that compiles nothing takes no lane.
case_a_commit_with_nothing_to_compile_takes_no_lane() {
  prepare no-lane
  echo "vapor_heavy_script() { echo \"lane \$1\" >>\"$here/log\"; }" >scripts/heavy.sh
  git commit --quiet -am lock
  install_the_hook
  : >log
  echo second >docs/a.md
  git commit --quiet -am second >commit.out 2>&1 || fail "$(cat commit.out)"
  [[ ! -s log ]] || fail "a commit of a document runs $(cat log)"
  # With a crate next to the document.
  echo third >docs/a.md
  echo third >core/daemon/src/lib.rs
  git commit --quiet -am third >commit.out 2>&1 || fail "$(cat commit.out)"
  # The hook, lint.sh, and test.sh each ask for it. In the hook the two
  # others are inside its job.
  [[ "$(grep -c '^lane build$' log)" == 3 ]] || fail "a commit of a crate runs $(cat log)"
  # A script compiles to nothing either.
  : >log
  echo '# more' >>scripts/tests/notes.sh
  git commit --quiet -am script >commit.out 2>&1 || fail "$(cat commit.out)"
  [[ ! -s log ]] || fail "a commit of a script runs $(cat log)"
  # Nothing is staged, and the checkout has a changed document. The branch
  # has nothing over `main`.
  git update-ref refs/remotes/origin/main HEAD
  : >log
  echo fourth >docs/a.md
  git commit --quiet --allow-empty -m empty >commit.out 2>&1 || fail "$(cat commit.out)"
  [[ ! -s log ]] || fail "an empty commit runs $(cat log)"
}

# The worktrees of a clone share the hook, so it also runs on a branch
# whose scripts are older.
case_the_hook_works_with_older_scripts() {
  prepare older
  sed -i.bak -e 's/ | --branch//' -e '/--branch/d' scripts/lint.sh
  # A test.sh that cannot compile without a run. The hook must not start it.
  printf '#!/bin/sh\necho "the old test.sh $*" >>"%s/log"\n' "$here" >scripts/test.sh
  rm scripts/*.bak
  ! grep -e --branch scripts/lint.sh || fail "lint.sh still knows --branch"
  git commit --quiet -am older
  git update-ref refs/remotes/origin/main HEAD
  echo second >core/daemon/src/lib.rs
  git commit --quiet -am second
  install_the_hook
  : >log
  git commit --quiet --amend -m reworded >commit.out 2>&1 || fail "$(cat commit.out)"
  a_commit_runs "rust/format check,rust/lint clippy,"
}

# A script that runs three parts side by side.
prepare_chains() {
  here="$TEST_ROOT/$1"
  mkdir -p "$here/logs"
  cat >"$here/chains.sh" <<CHAINS
set -euo pipefail
VAPOR_DIR="$here"
source "$ROOT_DIR/scripts/chains.sh"
vapor_runs_side_by_side() { $2; }
say() { echo "\$1" >>"$here/log"; }
until_there() { for ((i = 0; i < 1200; i++)); do [[ ! -e "$here/\$1" ]] || return 0; sleep 0.05; done; exit 9; }
step_a() { say "a starts"; : >"$here/a"; until_there b; echo "text of a"; say "a ends"; }
step_b() { say "b starts"; : >"$here/b"; until_there a; echo "text of b"; $3; say "b ends"; }
vapor_side_by_side step a b
echo "after the parts"
CHAINS
}

case_the_parts_run_side_by_side() {
  local status=0
  # Each one waits for the other, so one after the other cannot end.
  prepare_chains beside true true
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 || fail "status $?: $(cat "$here/out")"
  grep -qx 'after the parts' "$here/out" || fail "$(cat "$here/out")"
  grep -qE '^\[step\] a passed after [0-9]+ s$' "$here/out" || fail "$(cat "$here/out")"
  ! grep -q 'text of' "$here/out" || fail "the output of a part that passed is there"
  grep -qx 'text of b' "$here/logs/step-b.log" || fail "the log of b is not there"

  # One part fails: the other one ends, and the output has the name and
  # the log of the one that failed.
  prepare_chains broken true false
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 || status=$?
  [[ "$status" == 1 ]] || fail "status $status: $(cat "$here/out")"
  grep -q 'b FAILED with status 1' "$here/out" || fail "$(cat "$here/out")"
  grep -qx 'text of b' "$here/out" || fail "the log is not there: $(cat "$here/out")"
  grep -qx '\[step\] FAILED: b' "$here/out" || fail "$(cat "$here/out")"
  ! grep -qE 'text of a|after the parts' "$here/out" || fail "$(cat "$here/out")"
  grep -qx 'a ends' "$here/log" || fail "a did not end"
}

case_with_few_cores_the_parts_run_in_order() {
  local status=0
  prepare_chains order false false
  : >"$here/b"
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 || status=$?
  [[ "$status" == 1 ]] || fail "status $status: $(cat "$here/out")"
  [[ "$(tr '\n' ',' <"$here/log")" == "a starts,a ends,b starts," ]] || fail "$(cat "$here/log")"
  grep -qx 'text of a' "$here/out" || fail "the output is not there"
  grep -qE '^\[step\] a passed after [0-9]+ s$' "$here/out" || fail "no time of a: $(cat "$here/out")"
}

# A part of these cases ends only by the signal, so a signal that does not
# reach it must fail the case and not hold it.
ends_soon() {
  local end=$((SECONDS + 60))
  while [[ "$SECONDS" -lt "$end" ]]; do kill -0 "$1" 2>/dev/null || return 0; sleep 0.05; done
  kill -KILL "$1"
  fail "the script does not end after the signal"
}

# The signal comes when a part runs and is not in the list yet. The part
# after it does not start: it would have a second to say that it did.
case_a_signal_reaches_a_part_that_just_started() {
  local script status=0
  prepare_chains starting true true
  sed -e "s|^    VAPOR_CHAINS_GROUPS+=.*|    : >'$here/between'; sleep 1\n&|" "$ROOT_DIR/scripts/chains.sh" >"$here/slow.sh"
  grep -q "between" "$here/slow.sh" || fail "the moment is not there"
  sed -i.bak "s|^source .*|source '$here/slow.sh'|; /^vapor_side_by_side/,\$d" "$here/chains.sh"
  printf 'long_a() { sleep 300; }\nlong_b() { : >"%s/second"; sleep 300; }\nvapor_side_by_side long a b\n' "$here" >>"$here/chains.sh"
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 &
  script=$!
  for ((i = 0; i < 1200; i++)); do [[ ! -e "$here/between" ]] || break; sleep 0.05; done
  kill -TERM "$script"
  ends_soon "$script"
  wait "$script" || status=$?
  [[ "$status" == 143 ]] || fail "status $status: $(cat "$here/out")"
  [[ ! -e "$here/second" ]] || fail "a part starts after the signal"
}

# A shell that was just forked can lose a signal. This part does nothing
# at the first one, and the next one ends it.
case_a_signal_that_got_lost_comes_again() {
  local script status=0
  prepare_chains lost true true
  sed -i.bak '/^vapor_side_by_side/,$d' "$here/chains.sh"
  cat >>"$here/chains.sh" <<CHAINS
long_a() {
  "$BASH" -c 'trap "[[ -e \"$here/first\" ]] && exit 0; : >\"$here/first\"" TERM; : >"$here/ready"; for ((i = 0; i < 6000; i++)); do sleep 0.05; done'
}
long_b() { :; }
vapor_side_by_side long a b
CHAINS
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 &
  script=$!
  for ((i = 0; i < 1200; i++)); do [[ ! -e "$here/ready" ]] || break; sleep 0.05; done
  kill -TERM "$script"
  ends_soon "$script"
  wait "$script" || status=$?
  [[ "$status" == 143 && -e "$here/first" ]] || fail "status $status: $(cat "$here/out")"
}

# Whether a process runs. One that has ended stays in the list as `Z` until its
# parent collects it. After a part that is launchd, which can take a moment on a
# busy Mac, and `kill -0` finds the process until then. A `ps` that says nothing
# counts as a process that runs.
runs() { [[ "$(ps -o stat= -p "$1")" != Z* ]] && kill -0 "$1" 2>/dev/null; }

# A signal ends what the parts started, and not only their shells, and the
# script ends after all of it.
case_a_signal_ends_every_part() {
  local script child status=0
  prepare_chains signal true true
  cat >>"$here/chains.sh" <<CHAINS
long_a() { sleep 300; }
# Its shell ends at once, and the process under it takes a moment.
long_b() { "$BASH" -c 'trap "sleep 1; echo last >>\"$here/log\"; exit 0" TERM; echo \$\$ >"$here/child"; while :; do sleep 0.1; done'; true; }
vapor_side_by_side long a b
CHAINS
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 &
  script=$!
  for ((i = 0; i < 1200; i++)); do [[ ! -s "$here/child" ]] || break; sleep 0.05; done
  child="$(cat "$here/child")"
  runs "$child" || fail "the process of the part does not run"
  kill -TERM "$script"
  ends_soon "$script"
  wait "$script" || status=$?
  [[ "$status" == 143 ]] || fail "status $status: $(cat "$here/out")"
  grep -qx last "$here/log" || fail "the script ended before a process of a part"
  ! runs "$child" || fail "a process of a part still runs"
  ! grep -q '^\[long\] [ab] ' "$here/out" || fail "a stopped part has a result: $(cat "$here/out")"
}

# The signal goes to each process of a part. The one that its shell waits for can end
# before that shell has the signal. Here it ends alone, and with it the whole part.
case_a_part_whose_process_ends_first_says_nothing() {
  local script inner group status=0
  prepare_chains first true true
  sed -i.bak '/^vapor_side_by_side/,$d' "$here/chains.sh"
  cat >>"$here/chains.sh" <<CHAINS
long_a() { "$BASH" -c 'echo \$\$ >"$here/inner"; exec sleep 300'; }
long_b() { echo >"$here/second"; sleep 300; }
vapor_side_by_side long a b
CHAINS
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 &
  script=$!
  for ((i = 0; i < 1200; i++)); do [[ ! -s "$here/inner" || ! -s "$here/second" ]] || break; sleep 0.05; done
  inner="$(cat "$here/inner")"
  group="$(ps -o pgid= -p "$inner" | tr -d ' ')"
  kill -TERM "$inner"
  for ((i = 0; i < 1200; i++)); do kill -0 -- "-$group" 2>/dev/null || break; sleep 0.05; done
  kill -TERM "$script"
  ends_soon "$script"
  wait "$script" || status=$?
  [[ "$status" == 143 ]] || fail "status $status: $(cat "$here/out")"
  ! grep -q '^\[long\] [ab] ' "$here/out" || fail "a stopped part has a result: $(cat "$here/out")"
}

# The signal comes when the shell of a part has one of its two traps.
case_a_signal_between_the_traps_of_a_part_leaves_no_result() {
  local script status=0
  prepare_chains between true true
  awk -v wait="      : >'$here/between'; sleep 1" \
    '{ print } /^      trap / && !done { print wait; done = 1 }' "$ROOT_DIR/scripts/chains.sh" >"$here/slow.sh"
  grep -q "between" "$here/slow.sh" || fail "the moment is not there"
  sed -i.bak "s|^source .*|source '$here/slow.sh'|; /^vapor_side_by_side/,\$d" "$here/chains.sh"
  printf 'long_a() { sleep 300; }\nlong_b() { sleep 300; }\nvapor_side_by_side long a b\n' >>"$here/chains.sh"
  "$BASH" "$here/chains.sh" >"$here/out" 2>&1 &
  script=$!
  for ((i = 0; i < 1200; i++)); do [[ ! -e "$here/between" ]] || break; sleep 0.01; done
  kill -TERM "$script"
  ends_soon "$script"
  wait "$script" || status=$?
  [[ "$status" == 143 ]] || fail "status $status: $(cat "$here/out")"
  ! grep -q '^\[long\] [ab] ' "$here/out" || fail "a stopped part has a result: $(cat "$here/out")"
}

cases=(
  case_each_file_has_its_parts
  case_with_no_list_of_crates_everything_runs
  case_a_file_that_a_test_reads_runs_that_test
  case_a_change_runs_its_checks
  case_the_staged_files_decide
  case_a_clean_checkout_checks_the_whole_branch
  case_with_no_option_everything_runs
  case_a_script_test_that_fails_names_itself
  case_the_runner_starts_the_programs_of_the_named_crates
  case_a_test_runs_by_its_name
  case_the_parts_of_the_suites_are_the_whole
  case_each_rust_test_runs_in_one_part
  case_a_commit_compiles_and_runs_no_test
  case_a_commit_that_does_not_compile_is_refused
  case_a_commit_with_nothing_to_compile_takes_no_lane
  case_the_hook_works_with_older_scripts
  case_the_parts_run_side_by_side
  case_with_few_cores_the_parts_run_in_order
  case_a_signal_reaches_a_part_that_just_started
  case_a_signal_that_got_lost_comes_again
  case_a_signal_ends_every_part
  case_a_part_whose_process_ends_first_says_nothing
  case_a_signal_between_the_traps_of_a_part_leaves_no_result
)
run_cases parts "$TEST_ROOT" "${cases[@]}"
echo "[parts-test] OK"
