#!/usr/bin/env bash
# Every outside GitHub Action is used at an exact commit (a tag can be moved to other code),
# with the version it was taken from in a comment: `uses: owner/repo@<40 hex> # v1.2.3`.
set -euo pipefail
cd "$(dirname "$0")/.."
bad=$(grep -nE '^\s*-?\s*uses:\s' .github/workflows/*.yml | grep -vE 'uses:\s+\./' | grep -vE '@[0-9a-f]{40} # \S+' || true)
if [ -n "$bad" ]; then
  echo "Pin these actions to a commit SHA, with the version in a comment:"
  echo "$bad"
  exit 1
fi
echo "every action is pinned"
