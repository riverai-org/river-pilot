#!/usr/bin/env bash
# Builds the release APK, signs it with the release key, and checks the signature.
# The River Pilot Android workflow runs this; see README.md for the key and a local run.
set -euo pipefail

cd "$(dirname "$0")/.."
. scripts/env.sh

# 2100000000 is the largest version code Android tools and Google Play accept.
if [ $# -ne 1 ] || ! [[ $1 =~ ^[1-9][0-9]{0,9}$ ]] || [ "$1" -gt 2100000000 ]; then
    echo "usage: $0 <version-code>, from 1 to 2100000000" >&2
    exit 2
fi
version_code=$1

if [[ ! ${RIVER_PILOT_MIXPANEL_TOKEN:-} =~ ^[[:space:]]*([0-9a-fA-F]{32})?[[:space:]]*$ ]]; then
    echo "RIVER_PILOT_MIXPANEL_TOKEN must be empty or 32 hexadecimal digits" >&2
    exit 2
fi

for name in RIVER_PILOT_ANDROID_KEYSTORE_PATH RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD RIVER_PILOT_ANDROID_KEY_ALIAS RIVER_PILOT_ANDROID_KEY_PASSWORD; do
    if [ -z "${!name:-}" ]; then
        echo "$name is not set; a release needs the keystore, its password, the key alias and the key password" >&2
        exit 1
    fi
done
if [ ! -f "$RIVER_PILOT_ANDROID_KEYSTORE_PATH" ]; then
    echo "RIVER_PILOT_ANDROID_KEYSTORE_PATH names no file: $RIVER_PILOT_ANDROID_KEYSTORE_PATH" >&2
    exit 1
fi
# Gradle resolves a relative path from app/, not from the caller's directory.
case "$RIVER_PILOT_ANDROID_KEYSTORE_PATH" in
    /*) ;;
    *)
        echo "RIVER_PILOT_ANDROID_KEYSTORE_PATH must be an absolute path" >&2
        exit 1
        ;;
esac

apksigner=$(find "$ANDROID_HOME/build-tools" -name apksigner -type f | sort -V | tail -n 1)
if [ -z "$apksigner" ]; then
    echo "No apksigner under $ANDROID_HOME/build-tools; install an Android SDK build-tools package" >&2
    exit 1
fi

args=("-PriverPilot.android.version.code=$version_code")
# In CI, reuse the native libraries and Kotlin binding already built by the
# native and test jobs so the release job builds no Rust.
for spec in \
    RIVER_PILOT_RUST_LIBRARIES:rustLibrariesDir \
    RIVER_PILOT_KOTLIN_BINDING:kotlinBindingDir; do
    var=${spec%%:*}
    prop=${spec#*:}
    val=${!var:-}
    [ -n "$val" ] || continue
    case "$val" in
        /*) ;;
        *)
            echo "$var must be an absolute path" >&2
            exit 1
            ;;
    esac
    if [ ! -d "$val" ]; then
        echo "$var names no directory: $val" >&2
        exit 1
    fi
    args+=("-PriverPilot.$prop=$val")
done

./gradlew --console=plain "${args[@]}" :app:assembleRelease

built=app/build/outputs/apk/release/app-release.apk
scripts/check-notices.sh "$built"
python3 scripts/check-native-libs.py "$built"
python3 scripts/check-r8-keeps.py "$built" app/build/outputs/mapping/release/mapping.txt \
    app/build/outputs/mapping/release/usage.txt
out=build/release
mkdir -p "$out"
apk="$out/river-pilot-android.apk"
cp "$built" "$apk"

# Fails on an unsigned or damaged APK. Android installs an update only when this
# certificate matches the installed build's.
# apksigner names the signer by scheme ("V2 Signer") or by position ("Signer #1"), by version.
certificate=$("$apksigner" verify --print-certs "$apk" | sed -n 's/^.*certificate SHA-256 digest: //p' | sort -u)
if ! [[ $certificate =~ ^[0-9a-f]{64}$ ]]; then
    echo "apksigner did not report exactly one signing certificate for $apk: ${certificate:-none}" >&2
    exit 1
fi
digest=$(shasum -a 256 "$apk" | cut -d ' ' -f 1)

echo "apk=$PWD/$apk"
echo "version_code=$version_code"
echo "sha256=$digest"
echo "certificate_sha256=$certificate"
