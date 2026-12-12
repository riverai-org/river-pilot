#!/usr/bin/env bash
# Builds the multi-screen Android fixture APK for android-simulator.e2e.mjs and
# scripts/bench-android-simulator.py. Prints its absolute APK path.
# No Gradle, network, adb, or existing keystore. Nothing outside the temp directory is written.
set -euo pipefail

sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-"$HOME/Library/Android/sdk"}}
if [ ! -d "$sdk" ] && [ -d "$HOME/Android/Sdk" ]; then
  sdk="$HOME/Android/Sdk"
fi
tools_dir="${ANDROID_BUILD_TOOLS_VERSION:-$(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -exec basename {} \; | sort -V | tail -n 1)}"
tools="$sdk/build-tools/$tools_dir"
platform_dir="${ANDROID_PLATFORM:-$(find "$sdk/platforms" -mindepth 1 -maxdepth 1 -exec basename {} \; | sort -V | tail -n 1)}"
platform="$sdk/platforms/$platform_dir/android.jar"
if [ -z "${JAVA_HOME:-}" ] && [ -d '/Applications/Android Studio.app/Contents/jbr/Contents/Home' ]; then
  export JAVA_HOME='/Applications/Android Studio.app/Contents/jbr/Contents/Home'
  export PATH="$JAVA_HOME/bin:$PATH"
fi

out=$(mktemp -d "${TMPDIR:-/tmp}/river-pilot-android-fixture.XXXXXX")
cd "$out"
package="${RIVER_PILOT_FIXTURE_PKG:-ai.river.pilot.proof.p$(uuidgen | tr -d '-' | tr '[:upper:]' '[:lower:]')}"

mkdir -p res/values
cat >res/values/ids.xml <<'EOF'
<resources>
  <item type="id" name="sw_wifi"/>
  <item type="id" name="sw_mesh"/>
  <item type="id" name="sw_crash"/>
  <item type="id" name="status_code"/>
  <item type="id" name="orders_list"/>
  <item type="id" name="input_name"/>
  <item type="id" name="input_role"/>
  <item type="id" name="input_team"/>
  <item type="id" name="submit_profile_btn"/>
  <item type="id" name="unicode_input"/>
  <item type="id" name="save_unicode_btn"/>
  <item type="id" name="archive_btn"/>
  <item type="id" name="bench_switch"/>
  <item type="id" name="bench_input"/>
</resources>
EOF

cat >AndroidManifest.xml <<EOF
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="$package">
  <application
      android:label="River Pilot Screen Proof"
      android:debuggable="true"
      android:theme="@android:style/Theme.Material.Light.NoActionBar"
      android:allowBackup="false">
    <activity android:name=".Landing" android:exported="true" android:launchMode="singleTop">
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/>
        <category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity>
    <activity android:name=".Details" android:exported="false"/>
    <activity
        android:name=".BenchActivity"
        android:exported="true"
        android:launchMode="singleTop"
        android:windowSoftInputMode="adjustNothing">
      <intent-filter>
        <action android:name="android.intent.action.VIEW"/>
        <category android:name="android.intent.category.DEFAULT"/>
        <category android:name="android.intent.category.BROWSABLE"/>
        <data android:scheme="riverbench"/>
      </intent-filter>
    </activity>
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

cat >BenchActivity.java <<EOF
package $package;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.DialogInterface;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.inputmethod.InputMethodManager;
import android.widget.AdapterView;
import android.widget.BaseAdapter;
import android.widget.Button;
import android.widget.CompoundButton;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import org.json.JSONObject;

public class BenchActivity extends Activity {
    private static final String UNICODE_TARGET = "River Pilot \uD83D\uDE80 caf\u00E9 \u65E5\u672C\u8A9E";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        renderIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        renderIntent(intent);
    }

    @Override
    public void onBackPressed() {
        InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null && getWindow() != null && getWindow().getDecorView() != null) {
            imm.hideSoftInputFromWindow(getWindow().getDecorView().getWindowToken(), 0);
        }
    }

    private void renderIntent(Intent intent) {
        String scenario = "m1";
        if (intent != null) {
            Uri data = intent.getData();
            if (data != null && data.getHost() != null && !data.getHost().isEmpty()) {
                scenario = data.getHost();
            } else if (intent.getStringExtra("scenario") != null) {
                scenario = intent.getStringExtra("scenario");
            }
        }
        writeState(scenario, false, "");
        if ("t1".equals(scenario)) {
            buildT1Settings();
        } else if ("t2".equals(scenario)) {
            buildT2RecycledList();
        } else if ("t3".equals(scenario)) {
            buildT3FormOcclusion();
        } else if ("t4".equals(scenario)) {
            buildT4Unicode();
        } else if ("t5".equals(scenario)) {
            buildT5ModalDialog();
        } else {
            buildM1DenseScreen();
        }
    }

    private void writeState(String scenario, boolean passed, String detail) {
        try {
            JSONObject obj = new JSONObject();
            obj.put("scenario", scenario);
            obj.put("passed", passed);
            obj.put("detail", detail);
            File f = new File(getFilesDir(), "bench_state.json");
            FileOutputStream fos = new FileOutputStream(f, false);
            fos.write(obj.toString().getBytes(StandardCharsets.UTF_8));
            fos.close();
        } catch ( Exception ignored ) {
        }
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void buildM1DenseScreen() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(16), dp(32), dp(16), dp(16));

        final Switch sw = new Switch(this);
        sw.setId(R.id.bench_switch);
        sw.setText("Benchmark Turbo");
        root.addView(sw);

        final EditText input = new EditText(this);
        input.setId(R.id.bench_input);
        input.setHint("Benchmark input");
        root.addView(input);

        ScrollView scroll = new ScrollView(this);
        LinearLayout list = new LinearLayout(this);
        list.setOrientation(LinearLayout.VERTICAL);
        for (int i = 1; i <= 48; i++) {
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.VERTICAL);
            row.setClickable(true);
            row.setPadding(dp(8), dp(6), dp(8), dp(6));
            TextView title = new TextView(this);
            title.setText("Setting Row " + i);
            TextView sub = new TextView(this);
            sub.setText("Description for item " + i);
            row.addView(title);
            row.addView(sub);
            list.addView(row);
        }
        scroll.addView(list);
        root.addView(scroll, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));
        setContentView(root);
    }

    private void buildT1Settings() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(20), dp(48), dp(20), dp(20));

        final TextView status = new TextView(this);
        status.setId(R.id.status_code);
        status.setText("CODE:PENDING");
        status.setTextSize(18);
        root.addView(status);

        final Switch wifi = new Switch(this);
        wifi.setId(R.id.sw_wifi);
        wifi.setText("Wi-Fi Sync");
        wifi.setChecked(false);
        wifi.setPadding(0, dp(16), 0, dp(16));

        final Switch mesh = new Switch(this);
        mesh.setId(R.id.sw_mesh);
        mesh.setText("Bluetooth Mesh");
        mesh.setChecked(true);
        mesh.setPadding(0, dp(16), 0, dp(16));

        final Switch crash = new Switch(this);
        crash.setId(R.id.sw_crash);
        crash.setText("Crash Reports");
        crash.setChecked(false);
        crash.setPadding(0, dp(16), 0, dp(16));

        CompoundButton.OnCheckedChangeListener listener =
            new CompoundButton.OnCheckedChangeListener() {
                @Override
                public void onCheckedChanged(CompoundButton b, boolean isChecked) {
                    boolean ok = wifi.isChecked() && mesh.isChecked() && crash.isChecked();
                    String code = ok ? "CODE:SYNC-742" : "CODE:PENDING";
                    status.setText(code);
                    writeState("t1", ok, code);
                }
            };
        wifi.setOnCheckedChangeListener(listener);
        mesh.setOnCheckedChangeListener(listener);
        crash.setOnCheckedChangeListener(listener);

        root.addView(wifi);
        root.addView(mesh);
        root.addView(crash);
        setContentView(root);
    }

    private void buildT2RecycledList() {
        final FrameLayout container = new FrameLayout(this);
        container.setPadding(0, dp(36), 0, dp(24));
        ListView lv = new ListView(this);
        lv.setId(R.id.orders_list);
        lv.setAdapter(new BaseAdapter() {
            @Override public int getCount() { return 40; }
            @Override public Object getItem(int pos) { return pos + 1; }
            @Override public long getItemId(int pos) { return pos + 1; }
            @Override
            public View getView(int pos, View convertView, ViewGroup parent) {
                TextView tv = (convertView instanceof TextView)
                    ? (TextView) convertView
                    : new TextView(BenchActivity.this);
                int num = pos + 1;
                tv.setPadding(dp(20), dp(18), dp(20), dp(18));
                tv.setTextSize(16);
                String label = String.format("Order #%02d", num)
                    + (num == 28 ? " - Priority Bravo" : " - Standard");
                tv.setText(label);
                return tv;
            }
        });
        lv.setOnItemClickListener(new AdapterView.OnItemClickListener() {
            @Override
            public void onItemClick(AdapterView<?> parent, View view, int pos, long id) {
                int num = pos + 1;
                boolean ok = (num == 28);
                String code = ok ? "ORD-28-9914" : ("WRONG-" + num);
                writeState("t2", ok, code);
                TextView detail = new TextView(BenchActivity.this);
                detail.setGravity(Gravity.CENTER);
                detail.setTextSize(22);
                detail.setText("Order Detail\\nVerification: " + code);
                setContentView(detail);
            }
        });
        container.addView(lv);
        setContentView(container);
    }

    private void buildT3FormOcclusion() {
        FrameLayout root = new FrameLayout(this);
        root.setPadding(dp(20), dp(44), dp(20), dp(28));

        LinearLayout top = new LinearLayout(this);
        top.setOrientation(LinearLayout.VERTICAL);

        final EditText name = new EditText(this);
        name.setId(R.id.input_name);
        name.setHint("Full Name");
        top.addView(name);

        final EditText role = new EditText(this);
        role.setId(R.id.input_role);
        role.setHint("Role");
        top.addView(role);

        final EditText team = new EditText(this);
        team.setId(R.id.input_team);
        team.setHint("Team");
        top.addView(team);

        root.addView(top, new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.TOP
        ));

        final Button submit = new Button(this);
        submit.setId(R.id.submit_profile_btn);
        submit.setText("Submit Profile");
        submit.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                String n = name.getText().toString().trim();
                String r = role.getText().toString().trim();
                String t = team.getText().toString().trim();
                boolean ok = !n.isEmpty() && !r.isEmpty() && !t.isEmpty();
                writeState("t3", ok, n + "|" + r + "|" + t);
                submit.setText(ok ? "Profile Saved" : "Missing Fields");
            }
        });
        root.addView(submit, new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT,
            Gravity.BOTTOM
        ));
        setContentView(root);
        name.requestFocus();
    }

    private void buildT4Unicode() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(dp(20), dp(48), dp(20), dp(20));

        final EditText input = new EditText(this);
        input.setId(R.id.unicode_input);
        input.setHint("Enter multilingual note");
        root.addView(input);

        final Button save = new Button(this);
        save.setId(R.id.save_unicode_btn);
        save.setText("Save Note");
        save.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                String val = input.getText().toString();
                boolean ok = UNICODE_TARGET.equals(val);
                writeState("t4", ok, val);
                save.setText(ok ? "Unicode Verified" : "Mismatch");
            }
        });
        root.addView(save);
        setContentView(root);
        input.requestFocus();
    }

    private void buildT5ModalDialog() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setGravity(Gravity.CENTER);
        root.setPadding(dp(24), dp(48), dp(24), dp(24));

        final TextView label = new TextView(this);
        label.setText("Project Status: Active");
        label.setTextSize(20);
        root.addView(label);

        Button archive = new Button(this);
        archive.setId(R.id.archive_btn);
        archive.setText("Archive Project");
        archive.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                new AlertDialog.Builder(BenchActivity.this)
                    .setTitle("Confirm Archive?")
                    .setMessage("Archiving freezes project history.")
                    .setNegativeButton("Cancel", null)
                    .setPositiveButton("Confirm Archive", new DialogInterface.OnClickListener() {
                        @Override
                        public void onClick(DialogInterface d, int w) {
                            label.setText("Project Status: Archived");
                            writeState("t5", true, "ARCHIVED");
                        }
                    })
                    .show();
            }
        });
        root.addView(archive);
        setContentView(root);
    }
}
EOF

mkdir build_aapt gen classes
"$tools/aapt2" compile --dir res -o build_aapt/res.zip
"$tools/aapt2" link -I "$platform" \
  --manifest AndroidManifest.xml \
  --min-sdk-version 26 \
  --target-sdk-version 35 \
  --java gen \
  -o unsigned.apk \
  build_aapt/res.zip

javac --release 8 -Xlint:-options -encoding UTF-8 -classpath "$platform" -d classes \
  Landing.java Details.java BenchActivity.java gen/"$(echo "$package" | tr '.' '/')"/R.java
jar cf fixture.jar -C classes .
"$tools/d8" --min-api 26 --lib "$platform" --output . fixture.jar
zip -q unsigned.apk classes.dex
"$tools/zipalign" -f 4 unsigned.apk aligned.apk
trap 'rm -f proof.p12' EXIT
keytool -genkeypair -storetype PKCS12 -keystore proof.p12 -storepass disposable -alias proof \
  -keyalg RSA -keysize 2048 -validity 30 -dname 'CN=River Pilot Disposable Android Fixture' >&2
"$tools/apksigner" sign --ks proof.p12 --ks-pass pass:disposable --out "$package.apk" aligned.apk
"$tools/apksigner" verify "$package.apk"
printf '%s/%s.apk\n' "$(pwd -P)" "$package"
