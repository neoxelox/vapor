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
PRE_COMMIT_HOOK="$HOOKS_DIR/pre-commit"
MARKER="# vapor-managed-hook: pre-commit"

mkdir -p "$HOOKS_DIR"

if [[ "$MODE" == "uninstall" ]]; then
  if [[ -f "$PRE_COMMIT_HOOK" ]] && grep -qF "$MARKER" "$PRE_COMMIT_HOOK"; then
    rm -f "$PRE_COMMIT_HOOK"
    echo "[hooks] removed vapor-managed pre-commit hook"
  else
    echo "[hooks] no vapor-managed pre-commit hook to remove"
  fi
  exit 0
fi

if [[ -f "$PRE_COMMIT_HOOK" ]] && ! grep -qF "$MARKER" "$PRE_COMMIT_HOOK"; then
  BACKUP="$PRE_COMMIT_HOOK.bak"
  if [[ -e "$BACKUP" ]]; then
    echo "[hooks] refusing to overwrite existing $PRE_COMMIT_HOOK; $BACKUP already taken"
    echo "[hooks] move or delete one of those files and retry"
    exit 1
  fi
  mv "$PRE_COMMIT_HOOK" "$BACKUP"
  echo "[hooks] preserved existing pre-commit hook at $BACKUP"
fi

cat >"$PRE_COMMIT_HOOK" <<'HOOK'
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

chmod +x "$PRE_COMMIT_HOOK"
echo "[hooks] installed pre-commit hook at $PRE_COMMIT_HOOK"
echo "[hooks] runs: lint -> compile, and no test"
