package ai.river.pilot.simulator.a11y;

import android.content.AttributionSource;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.ContextWrapper;
import android.os.Build;
import android.os.Bundle;
import android.os.PersistableBundle;
import android.os.Process;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayDeque;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/**
 * Injects full UTF-8 text into the focused Android input field via {@link ClipboardManager} and
 * {@link AccessibilityNodeInfo#ACTION_PASTE} (falling back to {@link KeyEvent#KEYCODE_PASTE}),
 * suppressing Android 13+'s SystemUI clipboard preview overlay and restoring the prior clip once
 * asynchronous readback settles.
 */
final class ClipboardPaste {

    private static final String SHELL_PACKAGE = "com.android.shell";
    private static final String SUPPRESS_OVERLAY_EXTRA =
        "com.android.systemui.SUPPRESS_CLIPBOARD_OVERLAY";
    private static final long FOCUS_WAIT_MS = 400L;
    private static final long PASTE_VERIFY_TIMEOUT_MS = 600L;
    private static final long POLL_INTERVAL_MS = 15L;
    private static final int MAX_SEARCH_NODES = 1_000;

    private final ClipboardManager clipboard;

    private ClipboardPaste(ClipboardManager clipboard) {
        this.clipboard = clipboard;
    }

    static ClipboardPaste tryCreate() {
        try {
            Class<?> atClass = Class.forName("android.app.ActivityThread");
            Method systemMain = atClass.getDeclaredMethod("systemMain");
            Object thread = systemMain.invoke(null);
            Method getSysCtx = atClass.getDeclaredMethod("getSystemContext");
            Context base = (Context) getSysCtx.invoke(thread);
            Context shellCtx = new ShellContext(base);
            ClipboardManager manager =
                (ClipboardManager) shellCtx.getSystemService(Context.CLIPBOARD_SERVICE);
            if (manager == null) {
                return null;
            }
            try {
                Field ctxField = ClipboardManager.class.getDeclaredField("mContext");
                ctxField.setAccessible(true);
                ctxField.set(manager, shellCtx);
            } catch (Throwable ignored) {
            }
            return new ClipboardPaste(manager);
        } catch (Throwable ignored) {
            return null;
        }
    }

    String pasteJson(A11yReader reader, JSONObject req, AtomicBoolean running) {
        String text = req.optString("text", "");
        boolean clearFirst = req.optBoolean("clear", false);
        int targetWin = req.optInt("windowId", -1);
        long targetSourceId = req.optLong("sourceNodeId", 0L);
        String targetRid = req.optString("rid", "");
        int targetNodeIndex = req.optInt("nodeIndex", -1);

        boolean hasExplicitTarget =
            targetWin >= 0
                || targetSourceId != 0L
                || targetNodeIndex >= 0
                || (targetRid != null && !targetRid.isEmpty());

        String expectedRid = targetRid != null ? targetRid : "";
        A11yReader.LocatedEditable targetInfo = null;

        AccessibilityNodeInfo focus;
        if (hasExplicitTarget) {
            AccessibilityNodeInfo explicit =
                reader.locateNode(targetWin, targetSourceId, expectedRid, targetNodeIndex);
            if (explicit == null) {
                return Protocol.errorJson("target accessibility node is no longer present");
            }
            targetInfo = reader.locateEditableInVerifiedSubtree(explicit);
            if (targetInfo == null) {
                return Protocol.errorJson("target accessibility node is not an editable text field");
            }
            if (targetSourceId != 0L && targetInfo.sourceNodeId != targetSourceId) {
                return Protocol.errorJson("target accessibility node identity could not be verified");
            }
            AccessibilityNodeInfo editableTarget = targetInfo.node;
            if (!editableTarget.isFocused()) {
                boolean clickedOk = false;
                if (editableTarget.isClickable()) {
                    clickedOk = editableTarget.performAction(AccessibilityNodeInfo.ACTION_CLICK);
                }
                if (!clickedOk) {
                    editableTarget.performAction(AccessibilityNodeInfo.ACTION_FOCUS);
                }
                if (!clickedOk && explicit != editableTarget && explicit.isClickable()) {
                    explicit.performAction(AccessibilityNodeInfo.ACTION_CLICK);
                }
            }
            focus = awaitMatchingFocusedField(reader, targetInfo, targetSourceId, running);
            if (focus == null) {
                return Protocol.errorJson("target editable field did not acquire input focus");
            }
        } else {
            focus = awaitFocusedField(reader, running);
            if (focus == null) {
                return Protocol.errorJson("no editable input field is currently focused");
            }
        }

        int initialLen = lengthOf(focus);
        int prePasteLen = initialLen;
        if (clearFirst) {
            clearField(reader, focus);
            focus = awaitClearedFocusedField(
                reader,
                hasExplicitTarget,
                targetInfo,
                targetSourceId,
                running
            );
            if (focus == null) {
                return Protocol.errorJson("failed to clear existing text from target editable field");
            }
            prePasteLen = 0;
        }

        if (!running.get()) {
            return Protocol.errorJson("helper shutting down");
        }

        String beforeSig = signatureOf(focus);
        ClipData savedClip = null;
        boolean hadSaved = false;
        try {
            savedClip = clipboard.getPrimaryClip();
            hadSaved = true;
        } catch (Throwable ignored) {
        }

        ClipData newClip = quietClip(ClipData.newPlainText(null, text));
        clipboard.setPrimaryClip(newClip);

        String methodUsed = "keycode_paste";
        boolean verified = false;
        int observedLength = 0;
        try {
            // Re-read after setting the clip: TextView only advertises ACTION_PASTE while a clip exists.
            AccessibilityNodeInfo liveTarget = hasExplicitTarget
                ? awaitMatchingFocusedField(reader, targetInfo, targetSourceId, running)
                : awaitFocusedField(reader, running);
            if (hasExplicitTarget && liveTarget == null) {
                return Protocol.errorJson("target editable field lost focus before paste");
            }
            boolean pasted = false;
            if (liveTarget != null && supportsPasteAction(liveTarget)) {
                pasted = liveTarget.performAction(AccessibilityNodeInfo.ACTION_PASTE);
                if (pasted) {
                    methodUsed = "action_paste";
                }
            }
            if (!pasted) {
                if (hasExplicitTarget
                    && !matchesTargetIdentity(reader, currentEditable(reader), targetInfo, targetSourceId)) {
                    return Protocol.errorJson("target editable field lost focus before paste");
                }
                if (!injectKey(reader, KeyEvent.KEYCODE_PASTE)) {
                    if (liveTarget != null) {
                        CharSequence replacement = buildSetTextPayload(
                            liveTarget,
                            text,
                            clearFirst,
                            prePasteLen
                        );
                        if (replacement != null) {
                            Bundle setArgs = new Bundle();
                            setArgs.putCharSequence(
                                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                                replacement
                            );
                            if (liveTarget.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, setArgs)) {
                                methodUsed = "action_set_text";
                                pasted = true;
                            }
                        }
                    }
                    if (!pasted) {
                        return Protocol.errorJson("paste delivery rejected by input subsystem");
                    }
                }
            }

            long deadline = SystemClock.uptimeMillis() + PASTE_VERIFY_TIMEOUT_MS;
            while (running.get() && SystemClock.uptimeMillis() < deadline) {
                AccessibilityNodeInfo current = currentEditable(reader);
                if (hasExplicitTarget
                    && !matchesTargetIdentity(reader, current, targetInfo, targetSourceId)) {
                    break;
                }
                String nowSig = signatureOf(current);
                if (!nowSig.equals(beforeSig) || text.isEmpty()) {
                    verified = matchesExpected(current, text, clearFirst, prePasteLen);
                    observedLength = lengthOf(current);
                    if (verified || !nowSig.equals(beforeSig)) {
                        break;
                    }
                }
                SystemClock.sleep(POLL_INTERVAL_MS);
            }
            if (!verified && running.get()) {
                AccessibilityNodeInfo fin = currentEditable(reader);
                if (!hasExplicitTarget
                    || matchesTargetIdentity(reader, fin, targetInfo, targetSourceId)) {
                    verified = matchesExpected(fin, text, clearFirst, prePasteLen);
                    observedLength = lengthOf(fin);
                }
            }
        } finally {
            try {
                if (hadSaved && savedClip != null) {
                    clipboard.setPrimaryClip(quietClip(savedClip));
                } else if (Build.VERSION.SDK_INT >= 28) {
                    clipboard.clearPrimaryClip();
                } else {
                    clipboard.setPrimaryClip(quietClip(ClipData.newPlainText(null, "")));
                }
            } catch (Throwable ignored) {
            }
        }

        return "{\"ok\":true,\"method\":\""
            + methodUsed
            + "\",\"verified\":"
            + verified
            + ",\"observedLength\":"
            + observedLength
            + "}";
    }

    private static void clearField(A11yReader reader, AccessibilityNodeInfo field) {
        Bundle empty = new Bundle();
        empty.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, "");
        if (field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, empty)) {
            return;
        }
        CharSequence existing = effectiveText(field);
        if (existing != null && existing.length() > 0) {
            Bundle sel = new Bundle();
            sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0);
            sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, existing.length());
            if (field.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel)) {
                injectKey(reader, KeyEvent.KEYCODE_DEL);
            }
        }
    }

    /**
     * Builds the `ACTION_SET_TEXT` fallback payload without discarding existing contents when
     * `clearFirst` is false: allows direct replacement only when `clearFirst` was requested or the
     * field was confirmed empty (`prePasteLen == 0`), splices `text` at a collapsed cursor (or the
     * end when no selection is reported) for non-password fields, and returns `null` (failing
     * closed) for non-empty password fields or active non-empty text selections.
     */
    private static CharSequence buildSetTextPayload(
        AccessibilityNodeInfo target,
        String text,
        boolean clearFirst,
        int prePasteLen
    ) {
        if (clearFirst || prePasteLen == 0) {
            return text;
        }
        if (target.isPassword()) {
            return null;
        }
        CharSequence cur = effectiveText(target);
        if (cur == null || cur.length() != prePasteLen) {
            return null;
        }
        int selStart = target.getTextSelectionStart();
        int selEnd = target.getTextSelectionEnd();
        if (selStart < 0 || selEnd < 0) {
            return cur.toString() + text;
        }
        if (selStart == selEnd && selStart <= cur.length()) {
            return cur.subSequence(0, selStart).toString()
                + text
                + cur.subSequence(selStart, cur.length()).toString();
        }
        return null;
    }

    private static boolean supportsPasteAction(AccessibilityNodeInfo node) {
        List<AccessibilityNodeInfo.AccessibilityAction> actions = node.getActionList();
        if (actions == null) {
            return false;
        }
        for (int i = 0; i < actions.size(); i++) {
            AccessibilityNodeInfo.AccessibilityAction a = actions.get(i);
            if (a != null && a.getId() == AccessibilityNodeInfo.ACTION_PASTE) {
                return true;
            }
        }
        return false;
    }

    private static boolean injectKey(A11yReader reader, int keyCode) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(
            now,
            now,
            KeyEvent.ACTION_DOWN,
            keyCode,
            0,
            0,
            -1,
            0,
            0,
            InputDevice.SOURCE_KEYBOARD
        );
        KeyEvent up = new KeyEvent(
            now,
            now,
            KeyEvent.ACTION_UP,
            keyCode,
            0,
            0,
            -1,
            0,
            0,
            InputDevice.SOURCE_KEYBOARD
        );
        return reader.injectInputEvent(down, true) && reader.injectInputEvent(up, true);
    }

    private static ClipData quietClip(ClipData clip) {
        if (Build.VERSION.SDK_INT >= 33 && clip != null) {
            ClipDescription desc = clip.getDescription();
            if (desc != null) {
                PersistableBundle existing = desc.getExtras();
                PersistableBundle extras =
                    existing == null ? new PersistableBundle() : new PersistableBundle(existing);
                extras.putBoolean(SUPPRESS_OVERLAY_EXTRA, true);
                desc.setExtras(extras);
            }
        }
        return clip;
    }

    private static boolean matchesTargetIdentity(
        A11yReader reader,
        AccessibilityNodeInfo candidate,
        A11yReader.LocatedEditable target,
        long requestedSourceId
    ) {
        if (candidate == null || target == null || !candidate.isEditable() || !candidate.isFocused()) {
            return false;
        }
        if (target.windowId >= 0 && candidate.getWindowId() != target.windowId) {
            return false;
        }
        long requiredSource = requestedSourceId != 0L ? requestedSourceId : target.sourceNodeId;
        if (requiredSource != 0L) {
            // Never downgrade a known sourceNodeId to a weaker fallback when readSourceNodeId fails.
            return reader.readSourceNodeId(candidate) == requiredSource;
        }
        // Establish identity directly against the originally resolved `target.node`: on Android API
        // 14+, `AccessibilityNodeInfo.equals(Object)` compares `(mWindowId, mSourceNodeId,
        // mVirtualDescendantId)` across fresh wrapper instances even if reflective `getSourceNodeId`
        // is unavailable, and never mistakes another field that shifted into the old traversal index.
        return target.node != null && candidate.equals(target.node);
    }

    private static AccessibilityNodeInfo awaitMatchingFocusedField(
        A11yReader reader,
        A11yReader.LocatedEditable target,
        long requestedSourceId,
        AtomicBoolean running
    ) {
        long deadline = SystemClock.uptimeMillis() + FOCUS_WAIT_MS;
        while (running.get()) {
            AccessibilityNodeInfo field = currentEditable(reader);
            if (matchesTargetIdentity(reader, field, target, requestedSourceId)) {
                return field;
            }
            if (SystemClock.uptimeMillis() >= deadline) {
                return null;
            }
            SystemClock.sleep(POLL_INTERVAL_MS);
        }
        return null;
    }

    private static AccessibilityNodeInfo awaitClearedFocusedField(
        A11yReader reader,
        boolean hasExplicitTarget,
        A11yReader.LocatedEditable target,
        long requestedSourceId,
        AtomicBoolean running
    ) {
        long deadline = SystemClock.uptimeMillis() + FOCUS_WAIT_MS;
        while (running.get()) {
            AccessibilityNodeInfo field = currentEditable(reader);
            boolean validTarget = hasExplicitTarget
                ? matchesTargetIdentity(reader, field, target, requestedSourceId)
                : (field != null && field.isEditable());
            if (validTarget && lengthOf(field) == 0) {
                return field;
            }
            if (SystemClock.uptimeMillis() >= deadline) {
                return null;
            }
            SystemClock.sleep(POLL_INTERVAL_MS);
        }
        return null;
    }

    private static AccessibilityNodeInfo awaitFocusedField(A11yReader reader, AtomicBoolean running) {
        long deadline = SystemClock.uptimeMillis() + FOCUS_WAIT_MS;
        while (running.get()) {
            AccessibilityNodeInfo field = currentEditable(reader);
            if (field != null && field.isEditable()) {
                return field;
            }
            if (SystemClock.uptimeMillis() >= deadline) {
                return null;
            }
            SystemClock.sleep(POLL_INTERVAL_MS);
        }
        return null;
    }

    private static AccessibilityNodeInfo currentEditable(A11yReader reader) {
        AccessibilityNodeInfo focus = reader.findFocusedInput();
        if (focus == null) {
            return null;
        }
        if (focus.isEditable()) {
            return focus;
        }
        ArrayDeque<AccessibilityNodeInfo> queue = new ArrayDeque<AccessibilityNodeInfo>();
        queue.add(focus);
        for (int visited = 0; !queue.isEmpty() && visited < MAX_SEARCH_NODES; visited++) {
            AccessibilityNodeInfo cur = queue.poll();
            if (cur != focus && cur.isFocused() && cur.isEditable()) {
                return cur;
            }
            int n = cur.getChildCount();
            for (int i = 0; i < n; i++) {
                AccessibilityNodeInfo child = cur.getChild(i);
                if (child != null) {
                    queue.add(child);
                }
            }
        }
        return focus;
    }

    private static CharSequence effectiveText(AccessibilityNodeInfo node) {
        if (node == null) {
            return null;
        }
        if (Build.VERSION.SDK_INT >= 26) {
            try {
                if (node.isShowingHintText()) {
                    return "";
                }
            } catch (Throwable ignored) {
            }
        }
        return node.getText();
    }

    private static String signatureOf(AccessibilityNodeInfo node) {
        if (node == null) {
            return "<none>";
        }
        CharSequence raw = effectiveText(node);
        if (node.isPassword()) {
            return "pwd:" + (raw != null ? raw.length() : 0);
        }
        return "txt:" + (raw != null ? raw.toString() : "");
    }

    private static int lengthOf(AccessibilityNodeInfo node) {
        if (node == null) {
            return 0;
        }
        CharSequence raw = effectiveText(node);
        return raw != null ? raw.length() : 0;
    }

    private static boolean matchesExpected(
        AccessibilityNodeInfo node,
        String expected,
        boolean clearFirst,
        int prePasteLen
    ) {
        if (node == null) {
            return false;
        }
        CharSequence raw = effectiveText(node);
        if (raw == null) {
            return expected.isEmpty() && (clearFirst || prePasteLen == 0);
        }
        int expectedTotalLen = (clearFirst ? 0 : prePasteLen) + expected.length();
        if (node.isPassword()) {
            return raw.length() == expectedTotalLen;
        }
        String actual = raw.toString();
        if (clearFirst || prePasteLen == 0) {
            return actual.equals(expected);
        }
        return actual.length() == expectedTotalLen && actual.contains(expected);
    }

    private static final class ShellContext extends ContextWrapper {
        ShellContext(Context base) {
            super(base);
        }

        @Override
        public String getPackageName() {
            return SHELL_PACKAGE;
        }

        public String getOpPackageName() {
            return SHELL_PACKAGE;
        }

        @Override
        public AttributionSource getAttributionSource() {
            if (Build.VERSION.SDK_INT >= 31) {
                return new AttributionSource.Builder(Process.myUid())
                    .setPackageName(SHELL_PACKAGE)
                    .build();
            }
            return super.getAttributionSource();
        }
    }
}
