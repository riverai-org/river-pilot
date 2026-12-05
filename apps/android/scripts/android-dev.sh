#!/usr/bin/env bash
# Builds the debug APK, checks its native libraries (each ABI the app ships, 16 KB
# aligned, River Pilot's with its one JNI_OnLoad), and installs it on the one connected
# device or emulator.
set -euo pipefail

cd "$(dirname "$0")/.."
. scripts/env.sh

adb="$ANDROID_HOME/platform-tools/adb"
if [ "$("$adb" devices | grep -c -w device)" -ne 1 ]; then
    echo "Connect exactly one device with USB debugging on; \`$adb devices\` lists:" >&2
    "$adb" devices >&2
    exit 1
fi

./gradlew --console=plain :app:assembleDebug
apk=app/build/outputs/apk/debug/app-debug.apk
python3 scripts/check-native-libs.py "$apk"
"$adb" install -r "$apk"
"$adb" shell am start -n ai.river.pilot/.MainActivity
