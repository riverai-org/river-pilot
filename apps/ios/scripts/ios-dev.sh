#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
derived="${RIVER_PILOT_IOS_DERIVED_DATA:-${TMPDIR:-/tmp}/river-pilot-ios-derived}"
device=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --device) device="$2"; shift 2 ;;
        --list) xcrun devicectl list devices; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [[ -z "$device" ]]; then
    device="$(xcrun devicectl list devices --json-output /dev/stdout 2>/dev/null | python3 -c '
import json, sys
devices = json.load(sys.stdin)["result"]["devices"]
phones = [d for d in devices if d["hardwareProperties"]["deviceType"] == "iPhone"
          and d["connectionProperties"]["pairingState"] == "paired"]
if not phones:
    sys.exit("no paired iPhone; plug one in, tap Trust, and run `xcrun devicectl list devices`")
print(phones[0]["identifier"])
')"
fi
echo "==> device $device"

if [ ! -d RiverPilotSync/Artifacts/RiverPilotMobileFFI.xcframework ]; then
    echo "==> building the RiverPilotSync binding (scripts/build-sync.sh)"
    scripts/build-sync.sh
fi

echo "==> building Debug"
xcodebuild build \
    -project RiverPilot.xcodeproj -scheme RiverPilot -configuration Debug \
    -destination "id=$device" \
    -derivedDataPath "$derived" \
    -allowProvisioningUpdates \
    -quiet
app="$derived/Build/Products/Debug-iphoneos/RiverPilot.app"

echo "==> installing"
xcrun devicectl device install app --device "$device" "$app"
echo "==> launching"
xcrun devicectl device process launch --device "$device" --terminate-existing ai.river.pilot
