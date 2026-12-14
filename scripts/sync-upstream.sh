#!/usr/bin/env bash
# Pull rippelz/rustudio into `upstream`, then merge it into `main`. See FORK.md.
set -euo pipefail
git remote get-url upstream >/dev/null 2>&1 || git remote add upstream https://github.com/rippelz/rustudio
git fetch upstream main
git fetch origin
git checkout upstream
git merge --ff-only upstream/main
git push origin upstream
git checkout main
git merge --ff-only origin/main
if git merge --no-edit upstream; then
  echo "Merged. Build and test (cargo build --release && cargo test), then: git push origin main"
else
  echo "Conflicts: fix them, git commit, build and test, then: git push origin main" >&2
  exit 1
fi
