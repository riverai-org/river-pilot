#!/usr/bin/env bash
# What a run of a release workflow may do with the signing secrets. A
# dispatch is decided by the input it was given alone, whatever ref it runs
# on. Without one, a push of a release-* tag publishes the release channel,
# and a River Pilot push to main publishes the main channel (Android publishes
# from a tag or a dispatch only); anything else builds unsigned. A merge
# queue's group (merge_group) is checked like a pull request: whatever ref
# it names, it builds unsigned and never publishes.
# scripts/test_release_mode.py tests every case.
#
#   release-mode.sh river-pilot EVENT REF ACTION     publish, validate or unsigned
#   release-mode.sh android EVENT REF RELEASE  release or none
#
# EVENT and REF are github.event_name and github.ref; ACTION is the River Pilot
# dispatch's action and RELEASE the Android dispatch's release input.
set -euo pipefail

[ $# -eq 4 ] || { echo "usage: release-mode.sh river-pilot|android EVENT REF INPUT" >&2; exit 64; }
workflow=$1 event=$2 ref=$3 input=$4

tag_push() {
  [ "$event" = push ] && case "$ref" in refs/tags/release-*) true ;; *) false ;; esac
}

main_push() {
  [ "$event" = push ] && [ "$ref" = refs/heads/main ]
}

case "$workflow" in
  river-pilot)
    if [ "$event" = workflow_dispatch ]; then
      case "$input" in
        Publish) echo publish ;;
        'Validate only') echo validate ;;
        'Build only') echo unsigned ;;
        *) echo "release-mode.sh: unknown River Pilot action: $input" >&2; exit 64 ;;
      esac
    elif [ "$event" = merge_group ]; then
      echo unsigned
    elif tag_push || main_push; then
      echo publish
    else
      echo unsigned
    fi
    ;;
  android)
    # The release key signs reviewed code only: a dispatch releases from main.
    if [ "$event" = workflow_dispatch ]; then
      case "$input" in
        true) if [ "$ref" = refs/heads/main ]; then echo release; else echo none; fi ;;
        false) echo none ;;
        *) echo "release-mode.sh: the Android release input is true or false, not $input" >&2; exit 64 ;;
      esac
    elif tag_push; then
      echo release
    else
      echo none
    fi
    ;;
  *) echo "release-mode.sh: unknown workflow: $workflow" >&2; exit 64 ;;
esac
