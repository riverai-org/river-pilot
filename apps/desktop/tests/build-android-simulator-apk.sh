#!/usr/bin/env bash
# Builds the two-screen fixture for android-simulator.e2e.mjs. Prints its absolute APK path.
# No Gradle, network, adb, or existing keystore. Nothing outside the temp directory is written.
set -euo pipefail

sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-"$HOME/Library/Android/sdk"}}
if [ ! -d "$sdk" ] && [ -d "$HOME/Android/Sdk" ]; then
  sdk="$HOME/Android/Sdk"
fi
tools_dir=${ANDROID_BUILD_TOOLS_VERSION:-$(ls -1 "$sdk/build-tools" | sort -V | tail -n 1)}
tools="$sdk/build-tools/$tools_dir"
platform_dir=${ANDROID_PLATFORM:-$(ls -1 "$sdk/platforms" | sort -V | tail -n 1)}
platform="$sdk/platforms/$platform_dir/android.jar"
if [ -z "${JAVA_HOME:-}" ] && [ -d '/Applications/Android Studio.app/Contents/jbr/Contents/Home' ]; then
  export JAVA_HOME='/Applications/Android Studio.app/Contents/jbr/Contents/Home'
  export PATH="$JAVA_HOME/bin:$PATH"
fi

out=$(mktemp -d "${TMPDIR:-/tmp}/river-pilot-android-fixture.XXXXXX")
cd "$out"
package="ai.river.pilot.proof.p$(uuidgen | tr -d '-' | tr '[:upper:]' '[:lower:]')"
cat >AndroidManifest.xml <<EOF
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="$package">
  <application android:label="River Pilot Screen Proof" android:theme="@android:style/Theme.Material.NoActionBar" android:allowBackup="false">
    <activity android:name=".Landing" android:exported="true" android:launchMode="singleTop">
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity>
    <activity android:name=".Details" android:exported="false"/>
  </application>
</manifest>
EOF
cat >Landing.java <<EOF
package $package;
import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.widget.TextView;

public class Landing extends Activity {
    static TextView show(Activity activity, String name, int color) {
        TextView page = new TextView(activity);
        page.setGravity(Gravity.CENTER);
        page.setTextColor(0xffffffff);
        page.setTextSize(32);
        page.setText("RIVER_PILOT PROOF\\n" + name);
        page.setBackgroundColor(color);
        activity.setContentView(page);
        return page;
    }
    public void onCreate(Bundle state) {
        super.onCreate(state);
        TextView view = show(this, "Landing", 0xff00796b);
        view.setOnClickListener(new View.OnClickListener() {
            public void onClick(View v) {
                startActivity(new Intent(Landing.this, Details.class));
            }
        });
    }
}
EOF
cat >Details.java <<EOF
package $package;
import android.app.Activity;
import android.os.Bundle;
public class Details extends Activity {
    public void onCreate(Bundle state) {
        super.onCreate(state);
        Landing.show(this, "Details", 0xff673ab7);
    }
}
EOF

mkdir classes
javac --release 8 -classpath "$platform" -d classes Landing.java Details.java
jar cf fixture.jar -C classes .
"$tools/d8" --min-api 26 --lib "$platform" --output . fixture.jar
"$tools/aapt2" link -I "$platform" --manifest AndroidManifest.xml --min-sdk-version 26 --target-sdk-version 35 -o unsigned.apk
zip -q unsigned.apk classes.dex
"$tools/zipalign" -f 4 unsigned.apk aligned.apk
trap 'rm -f proof.p12' EXIT
keytool -genkeypair -storetype PKCS12 -keystore proof.p12 -storepass disposable -alias proof \
  -keyalg RSA -keysize 2048 -validity 30 -dname 'CN=River Pilot Disposable Android Fixture' >&2
"$tools/apksigner" sign --ks proof.p12 --ks-pass pass:disposable --out "$package.apk" aligned.apk
"$tools/apksigner" verify "$package.apk"
printf '%s/%s.apk\n' "$(pwd -P)" "$package"
