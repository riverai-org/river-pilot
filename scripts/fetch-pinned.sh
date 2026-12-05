#!/usr/bin/env bash
# Keeps FILE a copy of URL whose SHA-256 is SHA256. A FILE already there
# with that SHA-256, such as one a CI cache restored, is kept and nothing is
# downloaded, so a network failure cannot fail a run that has it. Anything
# else, a missing FILE or one with another SHA-256, is downloaded again and
# checked; a download that fails or does not match leaves no FILE behind.
#
#   scripts/fetch-pinned.sh FILE SHA256 URL
#
# Exits 0 with FILE in place, 1 when the download fails or does not match,
# and 64 on bad arguments. scripts/test_fetch_pinned.py tests it.
set -euo pipefail

[ $# -eq 3 ] || { echo "usage: fetch-pinned.sh FILE SHA256 URL" >&2; exit 64; }
file=$1 sha256=$2 url=$3
case $sha256 in
  *[!0-9a-f]*) echo "fetch-pinned.sh: $sha256 is not a lowercase SHA-256" >&2; exit 64 ;;
esac
[ ${#sha256} -eq 64 ] || { echo "fetch-pinned.sh: $sha256 is not a lowercase SHA-256" >&2; exit 64; }
name=$(basename -- "$file")

matches() {
  [ -f "$1" ] && echo "$sha256  $1" | sha256sum --check --strict --status
}

if matches "$file"; then
  echo "$name: kept; its SHA-256 matches"
  exit 0
fi
if [ -e "$file" ]; then
  echo "$name: its SHA-256 does not match; downloading it again"
fi

mkdir -p -- "$(dirname -- "$file")"
part="$file.part"
rm -f -- "$file" "$part"
# --retry-all-errors also retries a connection cut off mid-transfer (curl's
# exit 56), which plain --retry does not.
if ! curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$part" -- "$url"; then
  rm -f -- "$part"
  echo "fetch-pinned.sh: could not download $url" >&2
  exit 1
fi
if ! matches "$part"; then
  echo "fetch-pinned.sh: $url does not have the SHA-256 $sha256; it has $(sha256sum -- "$part" | cut -d' ' -f1)" >&2
  rm -f -- "$part"
  exit 1
fi
mv -f -- "$part" "$file"
echo "$name: downloaded; its SHA-256 matches"
