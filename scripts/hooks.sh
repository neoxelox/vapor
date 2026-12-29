#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="${1:-install}"

if [[ "$MODE" != "install" && "$MODE" != "uninstall" ]]; then
  echo "Usage: scripts/hooks.sh [install|uninstall]"
  exit 1
fi

# Resolve the hooks directory through git itself so worktrees (where
# `.git` is a file pointing at the shared common dir) work too.
if ! HOOKS_DIR="$(git -C "$ROOT_DIR" rev-parse --git-path hooks 2>/dev/null)"; then
  echo "[hooks] $ROOT_DIR is not a git repository"
  exit 1
fi
if [[ "$HOOKS_DIR" != /* ]]; then
  HOOKS_DIR="$ROOT_DIR/$HOOKS_DIR"
fi

mkdir -p "$HOOKS_DIR"

# A link can lead anywhere, so it is never ours, and one that leads nowhere
# is there too.
is_there() { [[ -e "$HOOKS_DIR/$1" || -L "$HOOKS_DIR/$1" ]]; }
is_ours() { [[ -f "$HOOKS_DIR/$1" && ! -L "$HOOKS_DIR/$1" ]] && grep -qF "# vapor-managed-hook: $1" "$HOOKS_DIR/$1"; }

if [[ "$MODE" == "uninstall" ]]; then
  for name in pre-commit pre-push; do
    if is_ours "$name"; then
      rm "${HOOKS_DIR:?}/${name:?}"
      echo "[hooks] removed vapor-managed $name hook"
    else
      echo "[hooks] no vapor-managed $name hook to remove"
    fi
  done
  exit 0
fi

# Both before the first one changes, so a refusal changes nothing.
for name in pre-commit pre-push; do
  if is_there "$name" && is_there "$name.bak" && ! is_ours "$name"; then
    echo "[hooks] refusing to overwrite existing $HOOKS_DIR/$name; $HOOKS_DIR/$name.bak already taken"
    echo "[hooks] move or delete one of those files and retry"
    exit 1
  fi
done
for name in pre-commit pre-push; do
  if is_there "$name" && ! is_ours "$name"; then
    mv "$HOOKS_DIR/$name" "$HOOKS_DIR/$name.bak"
    echo "[hooks] preserved existing $name hook at $HOOKS_DIR/$name.bak"
  fi
done

cat >"$HOOKS_DIR/pre-commit" <<'HOOK'
#!/usr/bin/env bash
# vapor-managed-hook: pre-commit
#
# Installed by scripts/hooks.sh. Runs lint for what the commit changes
# (scripts/parts.sh) and compiles it with its tests; a failure aborts the
# commit. It runs no test: CI runs every check and every test before a
# merge (AGENTS.md §8.4).
#
# The hook never runs clean.sh, which removes `.vapor` and with it a
# preserved or running e2e sandbox.
#
# Run scripts/hooks.sh install again after this file changes; remove
# the hook with scripts/hooks.sh uninstall.
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"

# Every worktree of the clone runs this hook. A branch from before
# parts.sh checks the whole repository, one whose lint.sh has no --branch
# gets --changed, one whose test.sh has no --no-run compiles only what
# clippy compiles, and one from before heavy.sh has no lock to take.
changed=()
takes_a_lane=true
if [[ -f "$REPO_ROOT/scripts/parts.sh" ]]; then
  changed=(--changed)
  # shellcheck source=scripts/parts.sh
  source "$REPO_ROOT/scripts/parts.sh"
  # An amend after a rebase has nothing staged: what is in the checkout is
  # not in the commit, and the branch says what to check.
  if git diff --cached --quiet && grep -q -e --branch "$REPO_ROOT/scripts/lint.sh"; then
    changed=(--branch)
  fi
  # Documents and scripts compile to nothing, so they wait for nobody.
  vapor_has_part '(everything|crate|app|driver|deny)' "$(vapor_changed_parts "${changed[@]}")" ||
    takes_a_lane=false
fi
if [[ "$takes_a_lane" == true && -f "$REPO_ROOT/scripts/heavy.sh" ]]; then
  # shellcheck source=scripts/heavy.sh
  source "$REPO_ROOT/scripts/heavy.sh"
  vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"
fi

cd "$REPO_ROOT"

echo "Linting source files..."
"$REPO_ROOT/scripts/lint.sh" ${changed[@]+"${changed[@]}"}

if grep -q -e --no-run "$REPO_ROOT/scripts/test.sh"; then
  echo "Compiling..."
  "$REPO_ROOT/scripts/test.sh" ${changed[@]+"${changed[@]}"} --no-run
fi

echo "All checks passed."
HOOK

cat >"$HOOKS_DIR/pre-push" <<'PUSH'
#!/usr/bin/env bash
# vapor-managed-hook: pre-push
#
# Installed by scripts/hooks.sh. Refuses a push that would publish a word
# of the private list of this machine (scripts/words.sh).
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
if [[ ! -f "$REPO_ROOT/scripts/words.sh" ]]; then
  echo "[words] this branch has no scripts/words.sh: nothing was checked" >&2
  exit 0
fi
exec "$REPO_ROOT/scripts/words.sh" push "$1"
PUSH

chmod +x "$HOOKS_DIR/pre-commit" "$HOOKS_DIR/pre-push"
echo "[hooks] installed the pre-commit and the pre-push hook in $HOOKS_DIR"
echo "[hooks] a commit runs: lint -> compile, and no test"
echo "[hooks] a push runs: the check for private words"
