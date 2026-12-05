#!/usr/bin/env bash
# Checks that a release APK carries the third-party notices its build wrote
# (the Gradle task thirdPartyNotices), byte for byte, where Settings reads them.
#
#   check-notices.sh APK
set -euo pipefail

cd "$(dirname "$0")/.."
apk=${1:?usage: check-notices.sh APK}
notices=app/build/generated/third-party-notices/THIRD-PARTY-NOTICES.txt
[ -s "$notices" ] || { echo "$notices is missing or empty; the release build writes it" >&2; exit 1; }
if ! unzip -p "$apk" assets/THIRD-PARTY-NOTICES.txt | cmp -s - "$notices"; then
    echo "$apk does not carry $notices as assets/THIRD-PARTY-NOTICES.txt" >&2
    exit 1
fi
echo "$apk carries its third-party notices"
