# shellcheck shell=bash
# Sourced by scope.sh, lint.sh, and test.sh: what a changed file belongs
# to. This is the one place that says it.
#
#   vapor_class_of <status> <file>
#       The class of the file, for the jobs of CI (scope.sh).
#   vapor_parts
#       Reads changed files, one on a line as `<status><tab><path>`, and
#       prints the parts of the repository to check, one on a line.
#   vapor_changed_parts [--changed | --branch]
#       The parts to check for the next commit, or for the whole branch.
#
# The parts are finer than the classes:
#
#   crate <name>   a crate of the workspace changed
#   reader <name>  a test of that crate reads the file, and the crate
#                  itself did not change
#   app, driver    the Mac app with what it bundles, and the Swift driver
#                  of Tier VM
#   script <name>  the test scripts/tests/<name>.sh covers the file
#   deny           the dependency check reads the file
#   docs           no build and no test reads the file
#   everything <file>  no rule names the file, or the whole repository
#                  depends on it
#
# When in doubt a file is `everything`. A wrong `everything` costs
# minutes, and a part that is missing hides a break until CI. A test that
# starts to read a file outside its crate gets a rule here in the same
# change, and scripts/tests/parts.sh fails when it has none.

VAPOR_PARTS_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# `status` is the letter of `git diff --name-status`: M for a change of
# the content, A and D for a file that came or went. A file under another
# name is both. scope.sh describes the classes.
vapor_class_of() {
  local status="$1" file="$2"
  case "$file" in
    # Two files of the Mac app that a test of the Rust workspace reads
    # on every system (`tools/vm/src/scenario.rs`). The macOS jobs run
    # that test, so they check a change of the content. They do not
    # check a change of the name: macOS folds case and Linux does not,
    # so a new spelling passes there and breaks here.
    apps/macos/Sources/VaporCore/AccessibilityID.swift)
      if [[ "$status" == M ]]; then echo macos; else echo core; fi
      ;;
    assets/locales/en.json)
      if [[ "$status" == M ]]; then echo apps; else echo core; fi
      ;;
    apps/macos/Sources/* | apps/macos/Tests/* | tools/vm/driver/*) echo macos ;;
    # The layout of these two apps is not known yet, so everything in
    # them is the app, Markdown too.
    apps/windows/*) echo windows ;;
    apps/linux/*) echo linux ;;
    # A test of the Rust workspace reads every file under `.github/`.
    .github/*) echo core ;;
    *.md | docs/* | .agents/* | .claude/* | LICENSE) echo docs ;;
    apps/macos/* | assets/macos/*) echo macos ;;
    # The CLI has it in the page at the end of a sign-in, on every system.
    assets/windows/unplated/vapor-256.png) echo core ;;
    assets/windows/*) echo windows ;;
    assets/linux/*) echo linux ;;
    assets/*) echo apps ;;
    *) echo core ;;
  esac
}

# The crates of the workspace, each as `<folder><tab><name>`, the longest
# folder first. Cargo has the list.
vapor_crates() {
  local metadata
  metadata="$(cargo metadata --no-deps --offline --format-version 1 \
    --manifest-path "$VAPOR_PARTS_ROOT/Cargo.toml" 2>/dev/null)" || return 1
  python3 -I -c '
import json, os, sys
workspace = json.load(sys.stdin)
rows = []
for package in workspace["packages"]:
    folder = os.path.relpath(os.path.dirname(package["manifest_path"]), workspace["workspace_root"])
    rows.append((folder.replace(os.sep, "/"), package["name"]))
for row in sorted(rows, key=lambda row: -len(row[0])):
    print("\t".join(row))
' <<<"$metadata"
}

# The parts of one file. `crates` has what vapor_crates printed.
vapor_parts_of() {
  local status="$1" file="$2" crates="$3" folder name class known=false
  class="$(vapor_class_of "$status" "$file")"

  # Who reads the file from outside its own part.
  case "$file" in
    apps/macos/Sources/VaporCore/AccessibilityID.swift | assets/locales/en.json | \
      core/providers/tests/fixtures/tls/*)
      echo "reader vapor-vm"
      ;;
    core/shared/src/constants.rs) echo "reader vapor-daemon" ;;
    # The page at the end of a sign-in holds the picture.
    assets/windows/unplated/vapor-256.png) echo "crate vapor-cli"; known=true ;;
    # What the published versions stored.
    core/daemon/tests/published/*) echo "reader vapor-lifecycle"; echo "reader vapor-vm"; echo app ;;
    .github/*) echo "reader vapor-e2e"; known=true ;;
    deny.toml) echo deny; echo "reader vapor-notices"; known=true ;;
    scripts/fuzz.sh) echo "reader vapor-fuzz" ;;
    # The notices name what the manifests link.
    */Cargo.toml) echo deny; echo "reader vapor-notices" ;;
  esac
  case "$file" in
    # The test of the lock reads every shell script.
    *.sh) echo "script heavy" ;;
    # These two compare the workflows with their lists of jobs and steps.
    .github/workflows/*.yml) echo "script proof"; echo "script scope" ;;
  esac
  case "$file" in
    .github/workflows/soak.yml) echo "script soak" ;;
    .github/workflows/search.yml) echo "script search" ;;
    # How the random search counts the orders of a program.
    core/daemon/src/runtime_drive_model_tests.rs) echo "script search" ;;
  esac
  case "$file" in
    # The test of this file searches them for one that reads a file of
    # another part.
    core/*.rs | tools/*.rs | scripts/tests/*.sh) echo "script parts" ;;
  esac

  case "$class" in
    docs) echo docs; return ;;
    macos | apps)
      case "$file" in
        tools/vm/driver/*) echo driver ;;
        apps/macos/scripts/*) echo "script installer"; echo "script package" ;;
        *) echo app ;;
      esac
      return
      ;;
  esac

  case "$file" in
    # What the checks of a commit are made of.
    scripts/hooks.sh | scripts/lint.sh | scripts/test.sh | scripts/parts.sh | scripts/chains.sh | \
      scripts/rust/lint.sh | scripts/rust/test.sh | scripts/rust/only.sh | scripts/rust/format.sh | \
      scripts/swift/lint.sh | scripts/swift/test.sh | scripts/swift/resources.sh | \
      scripts/version.sh | scripts/tests/cases.sh) ;;
    scripts/tests/*.sh) name="${file##*/}"; echo "script ${name%.sh}"; known=true ;;
    scripts/release.sh) echo "script release"; known=true ;;
    scripts/rollback.sh) echo "script release"; echo "script rollback"; known=true ;;
    scripts/heavy.sh | scripts/dotenv.sh | scripts/notes.sh | scripts/proof.sh | scripts/scope.sh | \
      scripts/search.sh | scripts/soak.sh | scripts/titles.sh | scripts/try.sh)
      name="${file##*/}"; echo "script ${name%.sh}"; known=true
      ;;
    scripts/changelog.sh) echo "script changelog"; echo "script version"; known=true ;;
    scripts/ran.sh) echo "script scope"; echo "script proof"; known=true ;;
    scripts/words.sh) echo "script words"; echo "script try"; known=true ;;
    # The test of the lock is the only one that they have.
    scripts/build.sh | scripts/cards.sh | scripts/clean.sh | scripts/e2e.sh | scripts/format.sh | scripts/fuzz.sh | \
      scripts/perf.sh | scripts/resources.sh | scripts/service-contract.sh | \
      scripts/vm.sh | scripts/rust/build.sh | scripts/rust/shipping.sh | scripts/swift/build.sh | \
      scripts/swift/format.sh)
      known=true
      ;;
  esac
  while [[ "$known" == false ]] && IFS=$'\t' read -r folder name; do
    if [[ -n "$folder" && "$file" == "$folder"/* ]]; then
      echo "crate $name"
      known=true
    fi
  done <<<"$crates"
  [[ "$known" == true ]] || echo "everything $file"
}

vapor_parts() {
  local status file crates
  if ! crates="$(vapor_crates)" || [[ -z "$crates" ]]; then
    echo "[parts] cargo does not list the crates of the workspace" >&2
    echo "everything Cargo.toml"
    return
  fi
  while IFS=$'\t' read -r status file; do
    [[ -z "$file" ]] || vapor_parts_of "$status" "$file" "$crates"
  done | sort -u
}

# What is staged. When nothing is, each change of the checkout, so a
# person can ask before `git add`.
vapor_changed_files() {
  local files
  files="$(git -C "$VAPOR_PARTS_ROOT" -c core.quotePath=false diff --cached --name-status --no-renames)" || return 1
  if [[ -z "$files" ]]; then
    files="$(git -C "$VAPOR_PARTS_ROOT" -c core.quotePath=false diff --name-status --no-renames &&
      git -C "$VAPOR_PARTS_ROOT" -c core.quotePath=false ls-files --others --exclude-standard | sed $'s/^/A\t/')" || return 1
  fi
  printf '%s\n' "$files"
}

# The files that this branch changes, in the same form: the index against
# the commit where the branch left `main`.
vapor_branch_files() {
  local base
  base="$(git -C "$VAPOR_PARTS_ROOT" merge-base HEAD origin/main 2>/dev/null)" || return 1
  git -C "$VAPOR_PARTS_ROOT" -c core.quotePath=false diff --cached --name-status --no-renames "$base"
}

# The parts to check. With `--branch`, or with nothing staged in a clean
# checkout, they are those of the whole branch, after the line `branch`.
# When git gives no answer, it is everything.
vapor_changed_parts() {
  local files=""
  if [[ "${1:---changed}" == "--changed" ]] && ! files="$(vapor_changed_files)"; then
    echo "everything git does not say what changed"
    return
  fi
  if [[ -z "$files" ]]; then
    echo branch
    if ! files="$(vapor_branch_files)"; then
      echo "everything git knows no commit that this branch shares with origin/main"
      return
    fi
  fi
  printf '%s\n' "$files" | vapor_parts
}

# The names of the parts of a kind: `vapor_names_of 'crate|reader' "$parts"`.
vapor_names_of() { sed -nE "s/^($1) //p" <<<"$2" | sort -u; }
vapor_has_part() { grep -qE "^$1( |\$)" <<<"$2"; }

# The line of `--changed` and `--branch`: vapor_say_plan <step> <parts>
# <what runs>.
vapor_say_plan() {
  local parts what="the next commit changes"
  if vapor_has_part branch "$2"; then
    what="this checks the whole branch, which changes"
  fi
  parts="$(awk '
    $1 == "everything" { sub(/^everything /, ""); all = all sep $0; sep = ", "; next }
    $1 == "docs" || $1 == "branch" { next }
    { print }
    END { if (all) print "files of the whole repository (" all ")" }' <<<"$2" | tr '\n' ',' | sed 's/,$//; s/,/, /g')"
  if [[ -z "$parts" ]]; then
    if vapor_has_part docs "$2"; then parts="documents only"; else parts="nothing"; fi
  fi
  echo "[$1] $what $parts. This runs $3. CI runs every check before a merge."
}
