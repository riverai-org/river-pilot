#!/usr/bin/env python3
"""JVM unit tests for the on-device Android Java helper (`ai.river.pilot.simulator.a11y.*`).

Compiles the real helper Java sources against minimal pure-JVM Android test doubles
(preserving AOSP-style node identity across fresh `AccessibilityNodeInfo` wrappers)
and verifies:
  1. Missing `sourceNodeId` (`0L`) + missing `rid` (`""`) with unfocusable `target`
     and focused `other` fails closed without clearing or pasting into `other`.
  2. Duplicate `resourceId` where another field sharing that `resourceId` holds focus
     fails closed without mutating `other`.
  3. Target disappearance BOTH during failed focus AND BEFORE lookup (`target` removed
     between `captureTreeJson()` and `performActionJson()` / `pasteJson()` so `other`
     already sits at `nodeIndex = 1`!) fails closed without clicking, clearing, or
     pasting into `other`.
  4. `Main.main` + `Protocol.serveClient` on `{"op":"quit"}` completes `reader.closeConfirmed()`
     and flushes `{"ok":true}` BEFORE exiting, AND propagates throwing `disconnect()`
     errors as `{"ok":false,"error":...}` while still closing and exiting cleanly.
  5. EOF / cancellation mid-paste restores the user's previous primary clipboard before
     `Main` terminates (`System.exit(0)`).
  6. Slow-drip unauthenticated connections (`1 byte` every `150 ms`) are cut off by the
     absolute `2,000 ms` pre-auth deadline (not extended per-read!), and concurrent
     connection floods beyond `MAX_CONCURRENT_CLIENTS = 4` are shed without blocking
     legitimate authenticated clients.
"""

from __future__ import annotations

import shutil
import socket
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

PILOT_ROOT = Path(__file__).resolve().parent.parent
HELPER_SRC = PILOT_ROOT / "crates/core/src/simulator/android/helper/src"


def find_java_tool(name: str) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    jbr = Path("/Applications/Android Studio.app/Contents/jbr/Contents/Home/bin") / name
    if jbr.is_file():
        return str(jbr)
    return None


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            break
        buf.extend(chunk)
    return bytes(buf)


MOCK_FRAMEWORK_SOURCES: dict[str, str] = {
    "android/os/Build.java": """
package android.os;
public final class Build {
    public static final class VERSION {
        public static int SDK_INT = 34;
    }
}
""",
    "android/os/BaseBundle.java": """
package android.os;
import java.util.HashMap;
import java.util.Map;
public class BaseBundle {
    public final Map<String, Object> map = new HashMap<>();
    public void putBoolean(String k, boolean v) { map.put(k, v); }
    public void putInt(String k, int v) { map.put(k, v); }
}
""",
    "android/os/Bundle.java": """
package android.os;
public final class Bundle extends BaseBundle {
    public CharSequence getCharSequence(String k) { return (CharSequence) map.get(k); }
    public void putCharSequence(String k, CharSequence v) { map.put(k, v); }
}
""",
    "android/os/PersistableBundle.java": """
package android.os;
public final class PersistableBundle extends BaseBundle {
    public PersistableBundle() {}
    public PersistableBundle(PersistableBundle from) { if (from != null) map.putAll(from.map); }
}
""",
    "android/os/Looper.java": """
package android.os;
public final class Looper {
    public static void prepareMainLooper() {}
}
""",
    "android/os/HandlerThread.java": """
package android.os;
public class HandlerThread extends Thread {
    public HandlerThread(String name) { super(name); }
    @Override public void start() {}
    public Looper getLooper() { return null; }
    public boolean quitSafely() { return true; }
}
""",
    "android/os/Process.java": """
package android.os;
public final class Process {
    public static int myUid() { return 2000; }
}
""",
    "android/os/SystemClock.java": """
package android.os;
public final class SystemClock {
    public static void sleep(long ms) {
        try { Thread.sleep(Math.min(ms, 25L)); } catch (InterruptedException ignored) {}
    }
    public static long uptimeMillis() { return System.nanoTime() / 1_000_000L; }
}
""",
    "android/graphics/Rect.java": """
package android.graphics;
public final class Rect {
    public int left, top, right, bottom;
    public Rect() {}
    public Rect(int l, int t, int r, int b) { left = l; top = t; right = r; bottom = b; }
}
""",
    "android/net/LocalSocket.java": """
package android.net;
import java.io.*;
import java.net.Socket;
public class LocalSocket {
    private final Socket sock;
    public LocalSocket(Socket sock) { this.sock = sock; }
    public void setSoTimeout(int ms) throws IOException { sock.setSoTimeout(ms); }
    public InputStream getInputStream() throws IOException { return sock.getInputStream(); }
    public OutputStream getOutputStream() throws IOException { return sock.getOutputStream(); }
    public void close() throws IOException { sock.close(); }
}
""",
    "android/net/LocalServerSocket.java": """
package android.net;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.util.concurrent.ConcurrentHashMap;
public class LocalServerSocket {
    public static final ConcurrentHashMap<String, Integer> PORTS = new ConcurrentHashMap<>();
    private final ServerSocket server;
    public LocalServerSocket(String name) throws IOException {
        this.server = new ServerSocket(0, 32, InetAddress.getByName("127.0.0.1"));
        PORTS.put(name, server.getLocalPort());
        System.err.println("BOUND_PORT=" + server.getLocalPort());
    }
    public LocalSocket accept() throws IOException { return new LocalSocket(server.accept()); }
    public void close() throws IOException { server.close(); }
}
""",
    "android/view/InputEvent.java": "package android.view; public abstract class InputEvent {}",
    "android/view/InputDevice.java": "package android.view; public final class InputDevice { public static final int SOURCE_KEYBOARD = 257; }",
    "android/view/KeyEvent.java": """
package android.view;
public class KeyEvent extends InputEvent {
    public static final int ACTION_DOWN = 0, ACTION_UP = 1, KEYCODE_DEL = 67, KEYCODE_PASTE = 279;
    public final int action, code;
    public KeyEvent(long d, long e, int action, int code, int rep, int meta, int dev, int sc, int fl, int src) {
        this.action = action; this.code = code;
    }
}
""",
    "android/accessibilityservice/AccessibilityServiceInfo.java": """
package android.accessibilityservice;
public class AccessibilityServiceInfo {
    public static final int FLAG_INCLUDE_NOT_IMPORTANT_VIEWS = 2, FLAG_REPORT_VIEW_IDS = 16, FLAG_RETRIEVE_INTERACTIVE_WINDOWS = 64;
    public int flags;
}
""",
    "android/view/accessibility/AccessibilityNodeInfo.java": """
package android.view.accessibility;
import android.graphics.Rect;
import android.os.Bundle;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
public class AccessibilityNodeInfo {
    public static final int FOCUS_INPUT = 1, ACTION_FOCUS = 1, ACTION_CLICK = 16, ACTION_LONG_CLICK = 32;
    public static final int ACTION_SCROLL_FORWARD = 4096, ACTION_SCROLL_BACKWARD = 8192, ACTION_PASTE = 32768;
    public static final int ACTION_SET_SELECTION = 131072, ACTION_SET_TEXT = 2097152;
    public static final String ACTION_ARGUMENT_SELECTION_START_INT = "START";
    public static final String ACTION_ARGUMENT_SELECTION_END_INT = "END";
    public static final String ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE = "SET_TEXT";
    public static int FLAG_PREFETCH_DESCENDANTS_DEPTH_FIRST = 2;
    public static int FLAG_PREFETCH_UNINTERRUPTIBLE = 16;
    public static int lastChildPrefetch = -1;

    private static final AtomicInteger NEXT_IDENTITY = new AtomicInteger(100);
    public static boolean PRESERVE_WRAPPER_EQUALITY = true;
    public static boolean DELAY_PASTE_READBACK = false;

    public final int nodeIdentity;
    private final AccessibilityNodeInfo backing;
    public int windowId = 1;
    public String rid = null;
    public String text = "";
    public String platformRoleDesc = null;
    public String extrasRoleDesc = null;
    public boolean showingHint = false;
    public int selStart = -1, selEnd = -1;
    public Rect bounds = new Rect(0, 0, 100, 50);
    public boolean editable = false, clickable = true, focused = false, canAcquireFocus = true;
    public boolean password = false, refuseClear = false, dropPaste = false;
    public Runnable onFocusAttempt = null;
    public int clickCount = 0, clearCount = 0, writeCount = 0;
    public final List<AccessibilityNodeInfo> children = new ArrayList<>();
    public final List<AccessibilityAction> actions = new ArrayList<>();

    public AccessibilityNodeInfo() {
        this.nodeIdentity = NEXT_IDENTITY.getAndIncrement();
        this.backing = this;
    }

    private AccessibilityNodeInfo(AccessibilityNodeInfo backing) {
        this.nodeIdentity = backing.nodeIdentity;
        this.backing = backing;
        this.windowId = backing.windowId;
        this.rid = backing.rid;
        this.text = backing.text;
        this.bounds = new Rect(backing.bounds.left, backing.bounds.top, backing.bounds.right, backing.bounds.bottom);
        this.editable = backing.editable;
        this.clickable = backing.clickable;
        this.focused = backing.focused;
        this.canAcquireFocus = backing.canAcquireFocus;
        this.password = backing.password;
        this.refuseClear = backing.refuseClear;
        this.dropPaste = backing.dropPaste;
        this.actions.addAll(backing.actions);
    }

    public AccessibilityNodeInfo copyWrapper() {
        return new AccessibilityNodeInfo(this.backing);
    }

    @Override
    public boolean equals(Object obj) {
        if (this == obj) return true;
        if (!PRESERVE_WRAPPER_EQUALITY || !(obj instanceof AccessibilityNodeInfo)) return false;
        AccessibilityNodeInfo other = (AccessibilityNodeInfo) obj;
        return this.windowId == other.windowId && this.nodeIdentity == other.nodeIdentity;
    }

    @Override
    public int hashCode() {
        return PRESERVE_WRAPPER_EQUALITY ? (windowId * 31 + nodeIdentity) : System.identityHashCode(this);
    }

    public int getWindowId() { return backing.windowId; }
    public int getChildCount() { return backing.children.size(); }
    public AccessibilityNodeInfo getChild(int i) { return backing.children.get(i).copyWrapper(); }
    public AccessibilityNodeInfo getChild(int i, int p) { lastChildPrefetch = p; return getChild(i); }
    public CharSequence getPackageName() { return "ai.app"; }
    public CharSequence getClassName() { return backing.editable ? "android.widget.EditText" : "android.widget.LinearLayout"; }
    public String getViewIdResourceName() { return backing.rid; }
    public CharSequence getText() { return DELAY_PASTE_READBACK ? "" : backing.text; }
    public CharSequence getContentDescription() { return null; }
    public CharSequence getHintText() { return null; }
    public CharSequence getStateDescription() { return null; }
    public boolean isShowingHintText() { return backing.showingHint; }
    public int getTextSelectionStart() { return backing.selStart; }
    public int getTextSelectionEnd() { return backing.selEnd; }
    public CharSequence getRoleDescription() { return backing.platformRoleDesc; }
    public Bundle getExtras() {
        if (backing.extrasRoleDesc == null) return null;
        Bundle b = new Bundle();
        b.putCharSequence("AccessibilityNodeInfo.roleDescription", backing.extrasRoleDesc);
        return b;
    }
    public void getBoundsInScreen(Rect out) { out.left = backing.bounds.left; out.top = backing.bounds.top; out.right = backing.bounds.right; out.bottom = backing.bounds.bottom; }
    public boolean isVisibleToUser() { return true; }
    public boolean isEnabled() { return true; }
    public boolean isClickable() { return backing.clickable; }
    public boolean isLongClickable() { return false; }
    public boolean isEditable() { return backing.editable; }
    public boolean isFocusable() { return backing.editable; }
    public boolean isFocused() { return backing.focused; }
    public boolean isCheckable() { return false; }
    public boolean isChecked() { return false; }
    public boolean isSelected() { return false; }
    public boolean isScrollable() { return false; }
    public boolean isPassword() { return backing.password; }
    public boolean isHeading() { return false; }
    public boolean performAction(int action) {
        if (action == ACTION_CLICK) backing.clickCount++;
        if (action == ACTION_FOCUS || action == ACTION_CLICK) {
            if (backing.onFocusAttempt != null) backing.onFocusAttempt.run();
            if (backing.canAcquireFocus) {
                backing.focused = true;
                android.app.UiAutomation.FOCUSED = backing;
                return true;
            }
            return false;
        }
        if (action == ACTION_PASTE && backing.editable) {
            if (!backing.dropPaste) {
                backing.text = backing.text + android.content.ClipboardManager.CURRENT_TEXT;
                backing.writeCount++;
            }
            System.err.println("PASTE_APPLIED");
            return true;
        }
        return false;
    }
    public boolean performAction(int action, Bundle args) {
        if (action == ACTION_SET_TEXT && backing.editable) {
            String val = String.valueOf(args.getCharSequence(ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE));
            if (val.isEmpty()) {
                if (backing.refuseClear) return false;
                backing.clearCount++;
            } else {
                backing.writeCount++;
            }
            backing.text = val;
            return true;
        }
        return false;
    }
    public List<AccessibilityAction> getActionList() { return backing.actions; }
    public RangeInfo getRangeInfo() { return null; }
    public static final class AccessibilityAction {
        private final int id;
        public AccessibilityAction(int id) { this.id = id; }
        public int getId() { return id; }
    }
    public static final class RangeInfo {
        public int getType() { return 0; }
        public float getMin() { return 0; }
        public float getMax() { return 0; }
        public float getCurrent() { return 0; }
    }
}
""",
    "android/view/accessibility/AccessibilityWindowInfo.java": """
package android.view.accessibility;
import android.graphics.Rect;
public final class AccessibilityWindowInfo {
    public static final int TYPE_APPLICATION = 1, TYPE_INPUT_METHOD = 2, TYPE_SYSTEM = 3;
    public static int lastRootPrefetch = -1;
    public int id = 1;
    public AccessibilityNodeInfo root;
    public int getId() { return id; }
    public int getType() { return TYPE_APPLICATION; }
    public int getLayer() { return 1; }
    public boolean isActive() { return true; }
    public boolean isFocused() { return true; }
    public CharSequence getTitle() { return "Test"; }
    public void getBoundsInScreen(Rect out) { out.left = 0; out.top = 0; out.right = 1080; out.bottom = 2400; }
    public AccessibilityNodeInfo getRoot() { return root != null ? root.copyWrapper() : null; }
    public AccessibilityNodeInfo getRoot(int p) { lastRootPrefetch = p; return getRoot(); }
}
""",
    "android/app/IUiAutomationConnection.java": "package android.app; public interface IUiAutomationConnection {}",
    "android/app/UiAutomationConnection.java": "package android.app; public class UiAutomationConnection implements IUiAutomationConnection { public UiAutomationConnection() {} }",
    "android/app/UiAutomation.java": """
package android.app;
import android.accessibilityservice.AccessibilityServiceInfo;
import android.os.Looper;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.util.Collections;
import java.util.List;
public final class UiAutomation {
    public static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;
    public static AccessibilityWindowInfo WINDOW;
    public static AccessibilityNodeInfo FOCUSED;
    public static long CLOSE_DELAY_MS = 0L;
    public static boolean THROW_ON_DISCONNECT = false;
    public static boolean REJECT_KEY_INJECTION = false;
    private final AccessibilityServiceInfo info = new AccessibilityServiceInfo();
    public UiAutomation(Looper l, IUiAutomationConnection c) {}
    public void connect(int flags) {}
    public void disconnect() {
        System.err.println("CLOSE_STARTED");
        if (THROW_ON_DISCONNECT) {
            throw new IllegalStateException("simulated disconnect failure");
        }
        if (CLOSE_DELAY_MS > 0) {
            try { Thread.sleep(CLOSE_DELAY_MS); } catch (InterruptedException ignored) {}
        }
        System.err.println("CLOSE_COMPLETED");
        System.err.println("FINAL_CLIP=" + android.content.ClipboardManager.CURRENT_TEXT);
    }
    public AccessibilityServiceInfo getServiceInfo() { return info; }
    public void setServiceInfo(AccessibilityServiceInfo i) {}
    public boolean clearCache() { return true; }
    public AccessibilityNodeInfo findFocus(int f) { return FOCUSED != null ? FOCUSED.copyWrapper() : null; }
    public boolean injectInputEvent(InputEvent ev, boolean sync) {
        if (REJECT_KEY_INJECTION) return false;
        if (ev instanceof KeyEvent && ((KeyEvent) ev).action == KeyEvent.ACTION_UP && ((KeyEvent) ev).code == KeyEvent.KEYCODE_PASTE) {
            if (FOCUSED != null && FOCUSED.editable) {
                FOCUSED.text = android.content.ClipboardManager.CURRENT_TEXT;
                FOCUSED.writeCount++;
            }
        }
        return true;
    }
    public List<AccessibilityWindowInfo> getWindows() {
        return WINDOW != null ? Collections.singletonList(WINDOW) : Collections.emptyList();
    }
    public AccessibilityNodeInfo getRootInActiveWindow() { return WINDOW != null ? WINDOW.getRoot() : null; }
}
""",
    "android/content/AttributionSource.java": """
package android.content;
public final class AttributionSource {
    public static final class Builder {
        public Builder(int uid) {}
        public Builder setPackageName(String p) { return this; }
        public AttributionSource build() { return new AttributionSource(); }
    }
}
""",
    "android/content/ClipDescription.java": """
package android.content;
import android.os.PersistableBundle;
public class ClipDescription {
    private PersistableBundle extras;
    public PersistableBundle getExtras() { return extras; }
    public void setExtras(PersistableBundle e) { extras = e; }
}
""",
    "android/content/ClipData.java": """
package android.content;
public class ClipData {
    public final String text;
    private final ClipDescription desc = new ClipDescription();
    private ClipData(String t) { this.text = t; }
    public static ClipData newPlainText(CharSequence l, CharSequence t) { return new ClipData(t != null ? t.toString() : ""); }
    public ClipDescription getDescription() { return desc; }
}
""",
    "android/content/ClipboardManager.java": """
package android.content;
public class ClipboardManager {
    public static volatile String CURRENT_TEXT = "";
    private ClipData primary;
    public Context mContext;
    public ClipData getPrimaryClip() { return primary; }
    public void setPrimaryClip(ClipData c) { primary = c; CURRENT_TEXT = c != null ? c.text : ""; }
    public void clearPrimaryClip() { primary = null; CURRENT_TEXT = ""; }
}
""",
    "android/content/Context.java": """
package android.content;
public abstract class Context {
    public static final String CLIPBOARD_SERVICE = "clipboard";
    public static final ClipboardManager CM = new ClipboardManager();
    public Object getSystemService(String name) { return CLIPBOARD_SERVICE.equals(name) ? CM : null; }
    public String getPackageName() { return "android"; }
    public AttributionSource getAttributionSource() { return null; }
}
""",
    "android/content/ContextWrapper.java": """
package android.content;
public class ContextWrapper extends Context {
    private final Context base;
    public ContextWrapper(Context b) { this.base = b; }
    @Override public Object getSystemService(String n) { return base.getSystemService(n); }
    @Override public String getPackageName() { return base.getPackageName(); }
}
""",
    "android/app/ActivityThread.java": """
package android.app;
import android.content.Context;
public final class ActivityThread {
    public static ActivityThread systemMain() { return new ActivityThread(); }
    public Context getSystemContext() { return new Context() {}; }
}
""",
    "org/json/JSONObject.java": """
package org.json;
import java.util.HashMap;
import java.util.Map;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
public class JSONObject {
    private final Map<String, String> vals = new HashMap<>();
    private static final Pattern KV = Pattern.compile("\\"([^\\"]+)\\"\\\\s*:\\\\s*(\\"(?:\\\\\\\\.|[^\\"])*\\"|true|false|-?[0-9]+)");
    public JSONObject(String json) throws Exception {
        String trimmed = json.trim();
        if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) throw new Exception("bad json");
        Matcher m = KV.matcher(trimmed);
        while (m.find()) {
            String k = m.group(1);
            String v = m.group(2);
            if (v.startsWith("\\"") && v.endsWith("\\"")) {
                v = v.substring(1, v.length() - 1).replace("\\\\\\"", "\\"").replace("\\\\\\\\", "\\\\");
            }
            vals.put(k, v);
        }
    }
    public String optString(String k, String fb) { return vals.getOrDefault(k, fb); }
    public int optInt(String k, int fb) { try { return vals.containsKey(k) ? Integer.parseInt(vals.get(k)) : fb; } catch (Exception e) { return fb; } }
    public long optLong(String k, long fb) { try { return vals.containsKey(k) ? Long.parseLong(vals.get(k)) : fb; } catch (Exception e) { return fb; } }
    public boolean optBoolean(String k, boolean fb) { return vals.containsKey(k) ? Boolean.parseBoolean(vals.get(k)) : fb; }
}
""",
    "ai/river/pilot/simulator/a11y/HelperJvmRepro.java": """
package ai.river.pilot.simulator.a11y;
import android.app.UiAutomation;
import android.content.ClipData;
import android.content.Context;
import android.graphics.Rect;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

public final class HelperJvmRepro {
    public static void main(String[] args) throws Exception {
        String mode = args[0];
        if ("paste_guards".equals(mode)) {
            runPasteGuards();
        } else if ("quit_order".equals(mode)) {
            UiAutomation.CLOSE_DELAY_MS = 300L;
            Main.main(new String[] {"jvm-quit-test"});
        } else if ("quit_throw".equals(mode)) {
            UiAutomation.THROW_ON_DISCONNECT = true;
            Main.main(new String[] {"jvm-quit-throw"});
        } else if ("cancel_paste".equals(mode)) {
            setupCancelPasteServer();
            Main.main(new String[] {"jvm-cancel-paste"});
        }
    }

    private static void setupCancelPasteServer() {
        Context.CM.setPrimaryClip(ClipData.newPlainText(null, "PRIOR_USER_CLIP"));
        AccessibilityNodeInfo root = new AccessibilityNodeInfo();
        AccessibilityNodeInfo field = new AccessibilityNodeInfo();
        field.editable = true; field.focused = true; field.canAcquireFocus = true;
        field.actions.add(new AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_PASTE));
        root.children.add(field);
        AccessibilityWindowInfo win = new AccessibilityWindowInfo();
        win.id = 1; win.root = root;
        UiAutomation.WINDOW = win;
        UiAutomation.FOCUSED = field;
        // Keep paste inside its verify loop so stdin EOF arrives while newClip is on the clipboard!
        AccessibilityNodeInfo.DELAY_PASTE_READBACK = true;
    }

    private static void runPasteGuards() throws Exception {
        AccessibilityNodeInfo root = new AccessibilityNodeInfo();
        AccessibilityNodeInfo target = new AccessibilityNodeInfo();
        target.editable = true; target.text = "TARGET"; target.canAcquireFocus = false; target.focused = false;
        target.bounds = new Rect(10, 100, 500, 180);
        target.actions.add(new AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_PASTE));
        AccessibilityNodeInfo other = new AccessibilityNodeInfo();
        other.editable = true; other.text = "KEEP_OTHER"; other.canAcquireFocus = true; other.focused = true;
        other.bounds = new Rect(10, 300, 500, 380);
        other.actions.add(new AccessibilityNodeInfo.AccessibilityAction(AccessibilityNodeInfo.ACTION_PASTE));
        root.children.add(target);
        root.children.add(other);

        AccessibilityWindowInfo win = new AccessibilityWindowInfo();
        win.id = 1; win.root = root;
        UiAutomation.WINDOW = win;
        UiAutomation.FOCUSED = other;

        A11yReader reader = A11yReader.connect();
        ClipboardPaste paste = ClipboardPaste.tryCreate();
        AtomicBoolean running = new AtomicBoolean(true);

        // Capture initial tree so `nodeIndex = 1` records `target`'s identity.
        reader.captureTreeJson();

        // Case 1: Missing sourceNodeId + missing rid, unfocusable target, focused other -> fail closed!
        String res1 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"OVERWRITE_BUG\\",\\"clear\\":true}"
        ), running);
        if (!res1.contains("\\"ok\\":false") || !"KEEP_OTHER".equals(other.text) || other.clearCount != 0 || other.writeCount != 0) {
            throw new AssertionError("Case 1 failed: res=" + res1);
        }

        // Case 2: Duplicate resourceId on both target and other -> fail closed!
        target.rid = "ai.app:id/dup";
        other.rid = "ai.app:id/dup";
        reader.captureTreeJson();
        String res2 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"rid\\":\\"ai.app:id/dup\\",\\"text\\":\\"OVERWRITE_DUP\\",\\"clear\\":true}"
        ), running);
        if (!res2.contains("\\"ok\\":false") || !"KEEP_OTHER".equals(other.text) || other.clearCount != 0 || other.writeCount != 0) {
            throw new AssertionError("Case 2 failed: res=" + res2);
        }

        // Case 3a: Target disappears BEFORE lookup (between `captureTreeJson`
        // and `performActionJson` / `pasteJson`) so `other` ALREADY sits at `nodeIndex = 1`!
        target.rid = null;
        other.rid = null;
        reader.captureTreeJson();
        root.children.remove(target); // Now `other` is at global traversal index 1!
        String actRemoved = reader.performActionJson(new JSONObject(
            "{\\"op\\":\\"action\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"action\\":\\"click\\"}"
        ));
        String pasteRemoved = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"PRE_LOOKUP_BUG\\",\\"clear\\":true}"
        ), running);
        if (!actRemoved.contains("\\"ok\\":false") || other.clickCount != 0) {
            throw new AssertionError("Case 3a action clicked wrong shifted node: " + actRemoved + " clicks=" + other.clickCount);
        }
        if (!pasteRemoved.contains("\\"ok\\":false") || !"KEEP_OTHER".equals(other.text) || other.clearCount != 0 || other.writeCount != 0) {
            throw new AssertionError("Case 3a paste mutated wrong shifted node: " + pasteRemoved + " other=" + other.text);
        }

        // Case 3b: Target disappears DURING failed focus attempt -> still fails closed!
        root.children.add(0, target);
        reader.captureTreeJson();
        target.onFocusAttempt = new Runnable() {
            @Override public void run() { root.children.remove(target); }
        };
        String res3b = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"SHIFTED_INDEX_BUG\\",\\"clear\\":true}"
        ), running);
        if (!res3b.contains("\\"ok\\":false") || !"KEEP_OTHER".equals(other.text) || other.clearCount != 0 || other.writeCount != 0) {
            throw new AssertionError("Case 3b failed: res=" + res3b);
        }

        // Case 4: Positive control — valid focus acquisition succeeds across fresh wrappers!
        target.onFocusAttempt = null;
        target.canAcquireFocus = true;
        other.focused = false;
        root.children.add(0, target);
        reader.captureTreeJson();
        String res4 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"HELLO_OK\\",\\"clear\\":true}"
        ), running);
        if (!res4.contains("\\"ok\\":true") || !res4.contains("\\"verified\\":true") || !"HELLO_OK".equals(target.text) || !"KEEP_OTHER".equals(other.text)) {
            throw new AssertionError("Case 4 failed: res=" + res4);
        }

        // Case 5: Unverifiable wrapper identity -> fails closed!
        AccessibilityNodeInfo.PRESERVE_WRAPPER_EQUALITY = false;
        String res5 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"NO_IDENTITY\\",\\"clear\\":true}"
        ), running);
        if (!res5.contains("\\"ok\\":false")) {
            throw new AssertionError("Case 5 failed: res=" + res5);
        }
        AccessibilityNodeInfo.PRESERVE_WRAPPER_EQUALITY = true;

        // Case 6: `clear: true` when clearing fails (`refuseClear = true`) MUST fail closed
        // instead of appending `"oldnew"` and reporting `verified: true`!
        target.text = "old";
        target.refuseClear = true;
        reader.captureTreeJson();
        String res6 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"new\\",\\"clear\\":true}"
        ), running);
        if (!res6.contains("\\"ok\\":false") || !"old".equals(target.text)) {
            throw new AssertionError("Case 6 (refused clear) must fail before pasting: res=" + res6 + " text=" + target.text);
        }
        target.refuseClear = false;

        // Case 7: Masked password field with pre-existing 8-char value (`clear: false`) when paste
        // is silently dropped (`dropPaste = true`) MUST report `verified: false` (requires 8 + 4 = 12 chars)!
        target.password = true;
        target.text = "existing"; // 8 chars >= 4-char paste
        target.dropPaste = true;
        reader.captureTreeJson();
        String res7 = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"pass\\",\\"clear\\":false}"
        ), running);
        if (!res7.contains("\\"verified\\":false")) {
            throw new AssertionError("Case 7 (dropped password paste) must report verified:false: " + res7);
        }
        target.dropPaste = false;
        String res7Ok = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"pass\\",\\"clear\\":false}"
        ), running);
        if (!res7Ok.contains("\\"verified\\":true")) {
            throw new AssertionError("Case 7b (appended password paste) must report verified:true: " + res7Ok);
        }

        // Case 8: Verify dynamic SDK prefetch mask (2 | 16 = 18) and roleDescription precedence!
        if (AccessibilityWindowInfo.lastRootPrefetch != 18 || AccessibilityNodeInfo.lastChildPrefetch != 18) {
            throw new AssertionError("Case 8a prefetch mask mismatch: root="
                + AccessibilityWindowInfo.lastRootPrefetch + " child=" + AccessibilityNodeInfo.lastChildPrefetch);
        }
        target.platformRoleDesc = "Switch";
        target.extrasRoleDesc = "LegacyIgnored";
        String treeRole1 = reader.captureTreeJson();
        if (!treeRole1.contains("\\"rd\\":\\"Switch\\"")) {
            throw new AssertionError("Case 8b expected platformRoleDesc Switch: " + treeRole1);
        }
        target.platformRoleDesc = null;
        target.extrasRoleDesc = "Tab";
        String treeRole2 = reader.captureTreeJson();
        if (!treeRole2.contains("\\"rd\\":\\"Tab\\"")) {
            throw new AssertionError("Case 8c expected extras fallback Tab: " + treeRole2);
        }

        // Case 9: Rejected ACTION_PASTE + rejected injectInputEvent with existing text ("old") and
        // `clear: false` must NEVER overwrite "old" with only "new"!
        target.password = false;
        target.actions.clear(); // no ACTION_PASTE advertised
        UiAutomation.REJECT_KEY_INJECTION = true;
        target.text = "old";
        target.selStart = -1;
        target.selEnd = -1;
        reader.captureTreeJson();
        String res9Append = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"new\\",\\"clear\\":false}"
        ), running);
        if (!res9Append.contains("\\"verified\\":true") || !"oldnew".equals(target.text)) {
            throw new AssertionError("Case 9a (append fallback) expected oldnew: res=" + res9Append + " text=" + target.text);
        }

        target.text = "old";
        target.selStart = 1;
        target.selEnd = 1;
        reader.captureTreeJson();
        String res9Mid = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"new\\",\\"clear\\":false}"
        ), running);
        if (!res9Mid.contains("\\"verified\\":true") || !"onewld".equals(target.text)) {
            throw new AssertionError("Case 9b (cursor splice fallback) expected onewld: res=" + res9Mid + " text=" + target.text);
        }

        // Non-empty selection with clear=false must fail closed without overwriting selected text.
        target.text = "old";
        target.selStart = 0;
        target.selEnd = 2;
        reader.captureTreeJson();
        String res9Sel = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"new\\",\\"clear\\":false}"
        ), running);
        if (!res9Sel.contains("\\"ok\\":false") || !"old".equals(target.text)) {
            throw new AssertionError("Case 9c (active selection clear=false) must fail closed: res=" + res9Sel + " text=" + target.text);
        }

        // Non-empty password field with clear=false + rejected key injection must fail closed without overwriting!
        target.password = true;
        target.text = "old";
        target.selStart = -1;
        target.selEnd = -1;
        reader.captureTreeJson();
        String res9Pwd = paste.pasteJson(reader, new JSONObject(
            "{\\"op\\":\\"paste\\",\\"windowId\\":1,\\"nodeIndex\\":1,\\"text\\":\\"new\\",\\"clear\\":false}"
        ), running);
        if (!res9Pwd.contains("\\"ok\\":false") || !"old".equals(target.text)) {
            throw new AssertionError("Case 9d (password clear=false rejected key) must fail closed: res=" + res9Pwd + " text=" + target.text);
        }
        UiAutomation.REJECT_KEY_INJECTION = false;

        System.out.println("PASTE_GUARDS_OK");
    }
}
""",
}


def start_helper_subprocess(
    java: str, cls_dir: Path, mode: str, secret: str
) -> tuple[subprocess.Popen[str], int]:
    proc = subprocess.Popen(
        [
            java,
            "-cp",
            str(cls_dir),
            "ai.river.pilot.simulator.a11y.HelperJvmRepro",
            mode,
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert proc.stdin is not None
    assert proc.stdout is not None
    assert proc.stderr is not None
    proc.stdin.write(secret + "\n")
    proc.stdin.flush()
    ready = proc.stdout.readline().strip()
    if ready != "RIVER_PILOT_A11Y_READY 1":
        msg = f"unexpected ready line: {ready!r}"
        raise AssertionError(msg)
    port_line = proc.stderr.readline().strip()
    return proc, int(port_line.split("=", 1)[1])


def close_proc(proc: subprocess.Popen[str]) -> None:
    for pipe in (proc.stdin, proc.stdout, proc.stderr):
        if pipe is not None and not pipe.closed:
            pipe.close()
    proc.kill()
    proc.wait()


def run_quit_subprocess(java: str, cls_dir: Path, mode: str) -> tuple[bytes, int, str]:
    secret = "a1" * 32
    proc, port = start_helper_subprocess(java, cls_dir, mode, secret)
    try:
        assert proc.stderr is not None
        with socket.create_connection(("127.0.0.1", port), timeout=5.0) as sock:
            auth = f'{{"op":"auth","token":"{secret}"}}'.encode()
            sock.sendall(len(auth).to_bytes(4, "big") + auth)
            rlen = int.from_bytes(recv_exact(sock, 4), "big")
            if recv_exact(sock, rlen) != b'{"ok":true}':
                msg = "auth failed"
                raise AssertionError(msg)

            quit_req = b'{"op":"quit"}'
            sock.sendall(len(quit_req).to_bytes(4, "big") + quit_req)
            qlen_bytes = recv_exact(sock, 4)
            if len(qlen_bytes) != 4:
                msg = "helper exited before writing quit reply!"
                raise AssertionError(msg)
            qlen = int.from_bytes(qlen_bytes, "big")
            reply = recv_exact(sock, qlen)

        rc = proc.wait(timeout=5.0)
        stderr_rest = proc.stderr.read()
        return reply, rc, stderr_rest
    finally:
        close_proc(proc)


def verify_cancel_paste_restores_clipboard(java: str, cls_dir: Path) -> None:
    secret = "b2" * 32
    proc, port = start_helper_subprocess(java, cls_dir, "cancel_paste", secret)
    try:
        assert proc.stdin is not None
        assert proc.stderr is not None
        with socket.create_connection(("127.0.0.1", port), timeout=5.0) as sock:
            auth = f'{{"op":"auth","token":"{secret}"}}'.encode()
            sock.sendall(len(auth).to_bytes(4, "big") + auth)
            rlen = int.from_bytes(recv_exact(sock, 4), "big")
            assert recv_exact(sock, rlen) == b'{"ok":true}'

            paste_req = b'{"op":"paste","text":"SENSITIVE_TOKEN_123","clear":false}'
            sock.sendall(len(paste_req).to_bytes(4, "big") + paste_req)
            applied = proc.stderr.readline().strip()
            assert applied == "PASTE_APPLIED"
            proc.stdin.close()
            rc_cancel = proc.wait(timeout=5.0)
            stderr_cancel = proc.stderr.read()
            assert rc_cancel == 0
            assert "FINAL_CLIP=PRIOR_USER_CLIP" in stderr_cancel
    finally:
        close_proc(proc)


def verify_auth_deadline_and_client_cap(java: str, cls_dir: Path) -> None:
    secret = "c3" * 32
    proc, port = start_helper_subprocess(java, cls_dir, "quit_order", secret)
    squatters: list[socket.socket] = []
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=5.0) as drip:
            drip.settimeout(1.0)
            t0 = time.monotonic()
            header_and_body = b"\x00\x00\x00\x40" + (b"x" * 64)
            for b in header_and_body:
                try:
                    drip.sendall(bytes([b]))
                    time.sleep(0.15)
                except OSError:
                    break
                if time.monotonic() - t0 > 3.2:
                    break
            try:
                leaked = drip.recv(16)
            except ConnectionResetError:
                leaked = b""
            elapsed = time.monotonic() - t0
            assert leaked == b""
            assert elapsed < 2.8, (
                f"slow-drip pre-auth lasted {elapsed:.2f}s > 2.0s deadline"
            )

        squatters.extend(
            socket.create_connection(("127.0.0.1", port), timeout=2.0) for _ in range(6)
        )
        time.sleep(0.1)
        shed_count = 0
        for sq in squatters:
            sq.settimeout(0.2)
            try:
                if sq.recv(16) == b"":
                    shed_count += 1
            except ConnectionResetError:
                shed_count += 1
            except OSError:
                pass
        assert shed_count >= 2, (
            "connections past MAX_CONCURRENT_CLIENTS=4 were not shed"
        )
    finally:
        for sq in squatters:
            sq.close()
        close_proc(proc)


class AndroidHelperJvmTests(unittest.TestCase):
    def test_paste_target_identity_guards_quit_clipboard_restore_and_auth_deadline(
        self,
    ) -> None:
        javac = find_java_tool("javac")
        java = find_java_tool("java")
        if not javac or not java:
            self.skipTest("JDK not installed on this host")

        with tempfile.TemporaryDirectory(prefix="rp-a11y-jvm-") as tmp:
            work = Path(tmp)
            src_dir = work / "src"
            cls_dir = work / "classes"
            cls_dir.mkdir(parents=True)
            java_files: list[str] = []

            for rel, content in MOCK_FRAMEWORK_SOURCES.items():
                dest = src_dir / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_text(content.strip() + "\n", encoding="utf-8")
                java_files.append(str(dest))

            java_files.extend(str(p) for p in sorted(HELPER_SRC.rglob("*.java")))

            subprocess.run(
                [
                    javac,
                    "--release",
                    "8",
                    "-Xlint:-options",
                    "-d",
                    str(cls_dir),
                    *java_files,
                ],
                check=True,
            )

            # 1. Verify pre-lookup & during-focus target disappearance + duplicate rid + clear/password guards
            r1 = subprocess.run(
                [
                    java,
                    "-cp",
                    str(cls_dir),
                    "ai.river.pilot.simulator.a11y.HelperJvmRepro",
                    "paste_guards",
                ],
                text=True,
                capture_output=True,
                check=True,
                timeout=15,
            )
            assert "PASTE_GUARDS_OK" in r1.stdout

            # 2. Verify normal 300ms delayed disconnect completes BEFORE {"ok":true} and process exit
            reply_ok, rc_ok, stderr_ok = run_quit_subprocess(
                java, cls_dir, "quit_order"
            )
            assert reply_ok == b'{"ok":true}'
            assert rc_ok == 0
            assert "CLOSE_STARTED" in stderr_ok
            assert "CLOSE_COMPLETED" in stderr_ok

            # 3. Verify throwing disconnect returns {"ok":false,"error":...} and exits cleanly
            reply_err, rc_err, stderr_err = run_quit_subprocess(
                java, cls_dir, "quit_throw"
            )
            assert b'"ok":false' in reply_err
            assert b"disconnecting UiAutomation failed" in reply_err
            assert rc_err == 0
            assert "CLOSE_STARTED" in stderr_err
            assert "CLOSE_COMPLETED" not in stderr_err

            # 4. EOF / cancellation mid-paste restores PRIOR_USER_CLIP before exit
            verify_cancel_paste_restores_clipboard(java, cls_dir)

            # 5. Absolute 2.0s pre-auth deadline + MAX_CONCURRENT_CLIENTS = 4 cap
            verify_auth_deadline_and_client_cap(java, cls_dir)


if __name__ == "__main__":
    unittest.main()
