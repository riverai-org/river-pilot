#!/usr/bin/env bash
# Scans commits for secrets with gitleaks, as CI's Audit workflow does.
# .gitleaks.toml allows the repository's known test fixtures by rule and path;
# if a .gitleaksignore file is present, it allows single historical findings
# by fingerprint.
#
#   scripts/scan-secrets.sh <base> <head>   # the commits in base..head, a branch's own
#   scripts/scan-secrets.sh <commit>        # every commit reachable from <commit>
#
# A merge commit is scanned for what it changes against its first parent, so
# a secret added while resolving a merge is found; plain `git log -p` shows
# no diff for a merge. gitleaks reports no leaks when Git cannot read the
# range it was given, so each revision is checked here first.
#
# Exits 0 when no secret is found, 1 when one is, 2 on bad arguments. Runs
# the gitleaks on PATH, or $GITLEAKS.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

usage() {
  echo "Usage: scripts/scan-secrets.sh <base> <head> | <commit>" >&2
  exit 2
}

commit() {
  git rev-parse --quiet --verify "$1^{commit}" ||
    { echo "scan-secrets.sh: no commit $1 in this clone" >&2; exit 2; }
}

case $# in
  1) commits="--full-history $(commit "$1")" ;;
  2)
    base=$(commit "$1")
    head=$(commit "$2")
    commits="$base..$head"
    ;;
  *) usage ;;
esac

cmd=(
  git --no-banner --redact --verbose --exit-code 1
  --config .gitleaks.toml
)
if [ -f .gitleaksignore ]; then
  cmd+=(--gitleaks-ignore-path .gitleaksignore)
fi
cmd+=(--log-opts="--diff-merges=first-parent $commits" .)

exec "${GITLEAKS:-gitleaks}" "${cmd[@]}"
