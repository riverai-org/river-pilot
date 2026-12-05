# Sourced by the scripts here: a JDK and the Android SDK, from Android Studio when the caller set neither.
studio_jdk="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
if [ -z "${JAVA_HOME:-}" ] && [ -x "$studio_jdk/bin/java" ]; then
    export JAVA_HOME="$studio_jdk"
fi
if [ -z "${ANDROID_HOME:-}" ] && [ -d "$HOME/Library/Android/sdk" ]; then
    export ANDROID_HOME="$HOME/Library/Android/sdk"
fi
if [ -z "${ANDROID_HOME:-}" ]; then
    echo "ANDROID_HOME is not set and no SDK is at ~/Library/Android/sdk; install Android Studio or set ANDROID_HOME" >&2
    exit 1
fi
