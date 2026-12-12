package ai.river.pilot.simulator.a11y;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import org.json.JSONObject;

/**
 * Manages a warm {@link UiAutomation} session with {@code FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES},
 * cache invalidation before reads, API 33+ depth-first uninterruptible prefetching, and semantic
 * node actions.
 */
final class A11yReader {

    private static final int PREFETCH_FLAGS = resolvePrefetchFlags();
    private static final Method ROLE_DESCRIPTION_GETTER = resolveRoleDescriptionGetter();
    private static final int HOLLOW_RETRIES = 12;
    private static final long HOLLOW_RETRY_SLEEP_MS = 20L;
    private static final int MAX_NODES = 4_000;
    private static final String ROLE_DESC_EXTRA = "AccessibilityNodeInfo.roleDescription";

    private static int resolvePrefetchFlags() {
        if (Build.VERSION.SDK_INT < 33) {
            return 0;
        }
        try {
            int depthFirst = AccessibilityNodeInfo.class
                .getField("FLAG_PREFETCH_DESCENDANTS_DEPTH_FIRST")
                .getInt(null);
            int uninterruptible = AccessibilityNodeInfo.class
                .getField("FLAG_PREFETCH_UNINTERRUPTIBLE")
                .getInt(null);
            return depthFirst | uninterruptible;
        } catch (Throwable ignored) {
            return 0;
        }
    }

    private static Method resolveRoleDescriptionGetter() {
        try {
            return AccessibilityNodeInfo.class.getMethod("getRoleDescription");
        } catch (Throwable ignored) {
            return null;
        }
    }

    // Through Android API 37 (`android.jar`), platform `AccessibilityNodeInfo` exposes no
    // `getRoleDescription()` method (unlike `getStateDescription()` added in API 30): Jetpack
    // `AccessibilityNodeInfoCompat.setRoleDescription` and Compose semantics store the role in
    // `getExtras().getCharSequence("AccessibilityNodeInfo.roleDescription")`. Probe a reflective
    // `getRoleDescription()` getter first for forward compatibility, then read the extras bundle.
    private static CharSequence readRoleDescription(AccessibilityNodeInfo node) {
        if (ROLE_DESCRIPTION_GETTER != null) {
            try {
                Object val = ROLE_DESCRIPTION_GETTER.invoke(node);
                if (val instanceof CharSequence && ((CharSequence) val).length() > 0) {
                    return (CharSequence) val;
                }
            } catch (Throwable ignored) {
            }
        }
        Bundle extras = node.getExtras();
        return extras != null ? extras.getCharSequence(ROLE_DESC_EXTRA) : null;
    }

    private final HandlerThread handlerThread;
    private final UiAutomation automation;
    private final Method sourceNodeIdMethod;
    private volatile boolean disconnected = false;
    private List<CapturedNode> lastCapturedNodes = Collections.emptyList();

    private A11yReader(
        HandlerThread handlerThread,
        UiAutomation automation,
        Method sourceNodeIdMethod
    ) {
        this.handlerThread = handlerThread;
        this.automation = automation;
        this.sourceNodeIdMethod = sourceNodeIdMethod;
    }

    static A11yReader connect() throws Exception {
        HandlerThread thread = new HandlerThread("river-pilot-uiautomation");
        thread.start();
        try {
            Object connection = Class.forName("android.app.UiAutomationConnection")
                .getDeclaredConstructor()
                .newInstance();
            Class<?> connIface = Class.forName("android.app.IUiAutomationConnection");
            UiAutomation ui = UiAutomation.class
                .getDeclaredConstructor(Looper.class, connIface)
                .newInstance(thread.getLooper(), connection);
            Method connectMethod = UiAutomation.class.getDeclaredMethod("connect", int.class);
            connectMethod.setAccessible(true);
            try {
                connectMethod.invoke(ui, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
            } catch (InvocationTargetException ite) {
                Throwable cause = ite.getCause();
                if (cause instanceof Exception) {
                    throw (Exception) cause;
                }
                throw ite;
            }
            AccessibilityServiceInfo info = ui.getServiceInfo();
            if (info != null) {
                info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
                    | AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS
                    | AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS;
                ui.setServiceInfo(info);
            }
            Method sourceId = null;
            try {
                sourceId = AccessibilityNodeInfo.class.getDeclaredMethod("getSourceNodeId");
                sourceId.setAccessible(true);
            } catch (Throwable ignored) {
            }
            return new A11yReader(thread, ui, sourceId);
        } catch (Exception err) {
            thread.quitSafely();
            throw err;
        }
    }

    boolean isDisconnected() {
        return disconnected;
    }

    void closeConfirmed() throws Exception {
        if (disconnected) {
            return;
        }
        try {
            Method disconnect = UiAutomation.class.getDeclaredMethod("disconnect");
            disconnect.setAccessible(true);
            try {
                disconnect.invoke(automation);
                disconnected = true;
            } catch (InvocationTargetException ite) {
                Throwable cause = ite.getCause();
                if (cause instanceof Exception) {
                    throw (Exception) cause;
                }
                if (cause instanceof Error) {
                    throw (Error) cause;
                }
                throw ite;
            }
        } finally {
            handlerThread.quitSafely();
        }
    }

    void close() {
        try {
            closeConfirmed();
        } catch (Throwable ignored) {
        }
    }

    void clearCache() {
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                automation.clearCache();
                return;
            }
            Class<?> clientCls =
                Class.forName("android.view.accessibility.AccessibilityInteractionClient");
            Object client = clientCls.getMethod("getInstance").invoke(null);
            try {
                Method perConn = clientCls.getMethod("clearCache", int.class);
                Field connField = UiAutomation.class.getDeclaredField("mConnectionId");
                connField.setAccessible(true);
                perConn.invoke(client, connField.getInt(automation));
            } catch (NoSuchMethodException older) {
                clientCls.getMethod("clearCache").invoke(client);
            }
        } catch (Throwable ignored) {
        }
    }

    AccessibilityNodeInfo findFocusedInput() {
        clearCache();
        return automation.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
    }

    boolean injectInputEvent(InputEvent event, boolean sync) {
        return automation.injectInputEvent(event, sync);
    }

    String captureTreeJson() {
        CaptureResult out = captureOnce();
        for (int attempt = 0; attempt < HOLLOW_RETRIES && out.isHollow; attempt++) {
            SystemClock.sleep(HOLLOW_RETRY_SLEEP_MS);
            out = captureOnce();
        }
        this.lastCapturedNodes = out.captured;
        return out.json;
    }

    private CaptureResult captureOnce() {
        clearCache();
        List<AccessibilityWindowInfo> windows = automation.getWindows();
        StringBuilder sb = new StringBuilder(16_384);
        sb.append("{\"ok\":true,\"sdkInt\":").append(Build.VERSION.SDK_INT).append(",\"windows\":[");

        int[] counts = new int[] {0, 0}; // [totalNodes, visibleContentNodes]
        List<CapturedNode> captured = new ArrayList<CapturedNode>(256);
        int windowWritten = 0;
        StringBuilder nodesBuf = new StringBuilder(16_384);

        if (windows != null && !windows.isEmpty()) {
            Rect winBounds = new Rect();
            for (int wIdx = 0; wIdx < windows.size(); wIdx++) {
                AccessibilityWindowInfo win = windows.get(wIdx);
                if (win == null) {
                    continue;
                }
                AccessibilityNodeInfo root = getWindowRoot(win);
                if (root == null) {
                    continue;
                }
                win.getBoundsInScreen(winBounds);
                int winId = win.getId();
                int winType = win.getType();
                int winLayer = win.getLayer();
                boolean active = win.isActive();
                boolean focused = win.isFocused();
                CharSequence pkg = root.getPackageName();

                if (windowWritten > 0) {
                    sb.append(',');
                }
                windowWritten++;
                sb.append("{\"id\":").append(winId)
                    .append(",\"type\":").append(winType)
                    .append(",\"layer\":").append(winLayer)
                    .append(",\"active\":").append(active)
                    .append(",\"focused\":").append(focused);
                appendOptString(sb, "pkg", pkg);
                appendOptString(sb, "title", win.getTitle());
                sb.append(",\"b\":[")
                    .append(winBounds.left).append(',')
                    .append(winBounds.top).append(',')
                    .append(winBounds.right).append(',')
                    .append(winBounds.bottom).append("]}");

                walkNode(root, winId, winType, -1, nodesBuf, counts, captured);
            }
        }

        if (counts[0] == 0) {
            AccessibilityNodeInfo activeRoot = automation.getRootInActiveWindow();
            if (activeRoot != null) {
                Rect r = new Rect();
                activeRoot.getBoundsInScreen(r);
                int winId = activeRoot.getWindowId();
                sb.append("{\"id\":").append(winId)
                    .append(",\"type\":").append(AccessibilityWindowInfo.TYPE_APPLICATION)
                    .append(",\"layer\":0,\"active\":true,\"focused\":true");
                appendOptString(sb, "pkg", activeRoot.getPackageName());
                sb.append(",\"b\":[")
                    .append(r.left).append(',')
                    .append(r.top).append(',')
                    .append(r.right).append(',')
                    .append(r.bottom).append("]}");
                walkNode(
                    activeRoot,
                    winId,
                    AccessibilityWindowInfo.TYPE_APPLICATION,
                    -1,
                    nodesBuf,
                    counts,
                    captured
                );
            }
        }

        sb.append("],\"nodes\":[").append(nodesBuf).append("]}");
        boolean hollow = counts[1] == 0;
        return new CaptureResult(sb.toString(), hollow, captured);
    }

    private void walkNode(
        AccessibilityNodeInfo node,
        int winId,
        int winType,
        int parentIdx,
        StringBuilder out,
        int[] counts,
        List<CapturedNode> captured
    ) {
        if (counts[0] >= MAX_NODES) {
            return;
        }
        int myIdx = counts[0]++;
        if (myIdx > 0) {
            out.append(',');
        }
        Rect bounds = new Rect();
        node.getBoundsInScreen(bounds);

        out.append("{\"w\":").append(winId).append(",\"p\":").append(parentIdx);
        long sourceId = readSourceNodeId(node);
        String rid = node.getViewIdResourceName();
        captured.add(new CapturedNode(winId, sourceId, rid, node));
        if (sourceId != 0L) {
            out.append(",\"sn\":").append(sourceId);
        }
        appendOptString(out, "pkg", node.getPackageName());
        appendOptString(out, "cls", node.getClassName());
        appendOptString(out, "rid", rid);
        if (!node.isPassword()) {
            appendOptString(out, "txt", node.getText());
        } else {
            CharSequence raw = node.getText();
            out.append(",\"txtLen\":").append(raw != null ? raw.length() : 0);
        }
        appendOptString(out, "desc", node.getContentDescription());
        if (Build.VERSION.SDK_INT >= 26) {
            appendOptString(out, "hint", node.getHintText());
        }
        if (Build.VERSION.SDK_INT >= 30) {
            appendOptString(out, "st", node.getStateDescription());
        }
        appendOptString(out, "rd", readRoleDescription(node));
        out.append(",\"b\":[")
            .append(bounds.left).append(',')
            .append(bounds.top).append(',')
            .append(bounds.right).append(',')
            .append(bounds.bottom).append(']');

        StringBuilder flags = new StringBuilder(14);
        if (node.isVisibleToUser()) flags.append('V');
        if (node.isEnabled()) flags.append('e');
        if (node.isClickable()) flags.append('c');
        if (node.isLongClickable()) flags.append('l');
        if (node.isEditable()) flags.append('E');
        if (node.isFocusable()) flags.append('f');
        if (node.isFocused()) flags.append('F');
        if (node.isCheckable()) flags.append('k');
        if (node.isChecked()) flags.append('K');
        if (node.isSelected()) flags.append('s');
        if (node.isScrollable()) flags.append('S');
        if (node.isPassword()) flags.append('p');
        if (Build.VERSION.SDK_INT >= 28 && node.isHeading()) flags.append('h');
        if (flags.length() > 0) {
            out.append(",\"f\":\"").append(flags).append('"');
        }

        List<AccessibilityNodeInfo.AccessibilityAction> actions = node.getActionList();
        if (actions != null && !actions.isEmpty()) {
            out.append(",\"a\":[");
            boolean firstAct = true;
            for (int i = 0; i < actions.size(); i++) {
                AccessibilityNodeInfo.AccessibilityAction act = actions.get(i);
                if (act == null) continue;
                int id = act.getId();
                if (!isRelevantAction(id)) continue;
                if (!firstAct) out.append(',');
                firstAct = false;
                out.append(id);
            }
            out.append(']');
        }

        AccessibilityNodeInfo.RangeInfo range = node.getRangeInfo();
        if (range != null) {
            out.append(",\"rng\":[")
                .append(range.getType()).append(',')
                .append(safeFloat(range.getMin())).append(',')
                .append(safeFloat(range.getMax())).append(',')
                .append(safeFloat(range.getCurrent())).append(']');
        }
        out.append('}');

        if (winType == AccessibilityWindowInfo.TYPE_APPLICATION && node.isVisibleToUser()) {
            CharSequence nt = node.getText();
            CharSequence nd = node.getContentDescription();
            if (node.isClickable()
                || node.isEditable()
                || node.isCheckable()
                || node.isScrollable()
                || (nt != null && nt.length() > 0)
                || (nd != null && nd.length() > 0)) {
                counts[1]++;
            }
        }

        int childCount = node.getChildCount();
        for (int i = 0; i < childCount && counts[0] < MAX_NODES; i++) {
            AccessibilityNodeInfo child = getChild(node, i);
            if (child != null) {
                walkNode(child, winId, winType, myIdx, out, counts, captured);
            }
        }
    }

    String performActionJson(JSONObject req) {
        int targetWin = req.optInt("windowId", -1);
        long targetSourceId = req.optLong("sourceNodeId", 0L);
        String targetRid = req.optString("rid", "");
        int targetNodeIndex = req.optInt("nodeIndex", -1);
        String actionName = req.optString("action", "click");

        AccessibilityNodeInfo target =
            locateNode(targetWin, targetSourceId, targetRid, targetNodeIndex);
        if (target == null) {
            return Protocol.errorJson("target accessibility node is no longer present");
        }
        boolean performed;
        if ("click".equals(actionName)) {
            performed = target.performAction(AccessibilityNodeInfo.ACTION_CLICK);
        } else if ("long_click".equals(actionName)) {
            performed = target.performAction(AccessibilityNodeInfo.ACTION_LONG_CLICK);
        } else if ("focus".equals(actionName)) {
            performed = target.performAction(AccessibilityNodeInfo.ACTION_FOCUS);
            if (!performed && target.isClickable()) {
                performed = target.performAction(AccessibilityNodeInfo.ACTION_CLICK);
            }
        } else if ("set_text".equals(actionName)) {
            Bundle args = new Bundle();
            args.putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                req.optString("text", "")
            );
            performed = target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
        } else if ("scroll_forward".equals(actionName)) {
            performed = target.performAction(AccessibilityNodeInfo.ACTION_SCROLL_FORWARD);
        } else if ("scroll_backward".equals(actionName)) {
            performed = target.performAction(AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD);
        } else {
            return Protocol.errorJson("unsupported node action: " + actionName);
        }
        return "{\"ok\":true,\"performed\":" + performed + "}";
    }

    AccessibilityNodeInfo locateNode(
        int targetWin,
        long targetSourceId,
        String targetRid,
        int targetNodeIndex
    ) {
        String cleanRid = targetRid != null ? targetRid : "";
        if (targetSourceId != 0L) {
            return findLiveNodeBySourceId(targetWin, targetSourceId);
        }
        if (targetNodeIndex >= 0) {
            // Anchor indexed lookups to the node identity captured during `captureTreeJson()`,
            // never to whichever node currently sits at `targetNodeIndex` in a mutated live tree.
            CapturedNode orig = getCapturedNode(targetWin, targetNodeIndex, cleanRid);
            if (orig == null) {
                return null;
            }
            if (orig.sourceNodeId != 0L) {
                return findLiveNodeBySourceId(orig.windowId, orig.sourceNodeId);
            }
            return findLiveNodeEqualTo(orig.windowId, orig.node);
        }
        if (!cleanRid.isEmpty()) {
            return findUniqueLiveNodeByRid(targetWin, cleanRid);
        }
        return null;
    }

    private CapturedNode getCapturedNode(int targetWin, int targetNodeIndex, String expectedRid) {
        if (targetNodeIndex < 0 || targetNodeIndex >= lastCapturedNodes.size()) {
            return null;
        }
        CapturedNode entry = lastCapturedNodes.get(targetNodeIndex);
        if (targetWin >= 0 && entry.windowId != targetWin) {
            return null;
        }
        if (!expectedRid.isEmpty() && !expectedRid.equals(entry.rid)) {
            return null;
        }
        return entry;
    }

    private AccessibilityNodeInfo findLiveNodeBySourceId(int targetWin, long targetSourceId) {
        clearCache();
        List<AccessibilityWindowInfo> windows = automation.getWindows();
        int[] visited = new int[] {0};
        if (windows != null && !windows.isEmpty()) {
            for (int i = 0; i < windows.size(); i++) {
                AccessibilityWindowInfo win = windows.get(i);
                if (win == null) continue;
                if (targetWin >= 0 && win.getId() != targetWin) continue;
                AccessibilityNodeInfo root = getWindowRoot(win);
                if (root == null) continue;
                AccessibilityNodeInfo hit = searchBySourceId(root, targetSourceId, visited);
                if (hit != null) {
                    return hit;
                }
            }
        } else {
            AccessibilityNodeInfo root = automation.getRootInActiveWindow();
            if (root != null && (targetWin < 0 || root.getWindowId() == targetWin)) {
                return searchBySourceId(root, targetSourceId, visited);
            }
        }
        return null;
    }

    private AccessibilityNodeInfo searchBySourceId(
        AccessibilityNodeInfo node,
        long targetSourceId,
        int[] visited
    ) {
        if (visited[0]++ >= MAX_NODES) {
            return null;
        }
        if (readSourceNodeId(node) == targetSourceId) {
            return node;
        }
        int children = node.getChildCount();
        for (int i = 0; i < children && visited[0] < MAX_NODES; i++) {
            AccessibilityNodeInfo child = getChild(node, i);
            if (child != null) {
                AccessibilityNodeInfo hit = searchBySourceId(child, targetSourceId, visited);
                if (hit != null) {
                    return hit;
                }
            }
        }
        return null;
    }

    private AccessibilityNodeInfo findLiveNodeEqualTo(int targetWin, AccessibilityNodeInfo origNode) {
        if (origNode == null) {
            return null;
        }
        clearCache();
        List<AccessibilityWindowInfo> windows = automation.getWindows();
        int[] visited = new int[] {0};
        if (windows != null && !windows.isEmpty()) {
            for (int i = 0; i < windows.size(); i++) {
                AccessibilityWindowInfo win = windows.get(i);
                if (win == null) continue;
                if (targetWin >= 0 && win.getId() != targetWin) continue;
                AccessibilityNodeInfo root = getWindowRoot(win);
                if (root == null) continue;
                AccessibilityNodeInfo hit = searchByNodeEquals(root, origNode, visited);
                if (hit != null) {
                    return hit;
                }
            }
        } else {
            AccessibilityNodeInfo root = automation.getRootInActiveWindow();
            if (root != null && (targetWin < 0 || root.getWindowId() == targetWin)) {
                return searchByNodeEquals(root, origNode, visited);
            }
        }
        return null;
    }

    private AccessibilityNodeInfo searchByNodeEquals(
        AccessibilityNodeInfo node,
        AccessibilityNodeInfo origNode,
        int[] visited
    ) {
        if (visited[0]++ >= MAX_NODES) {
            return null;
        }
        if (node.equals(origNode)) {
            return node;
        }
        int children = node.getChildCount();
        for (int i = 0; i < children && visited[0] < MAX_NODES; i++) {
            AccessibilityNodeInfo child = getChild(node, i);
            if (child != null) {
                AccessibilityNodeInfo hit = searchByNodeEquals(child, origNode, visited);
                if (hit != null) {
                    return hit;
                }
            }
        }
        return null;
    }

    private AccessibilityNodeInfo findUniqueLiveNodeByRid(int targetWin, String targetRid) {
        clearCache();
        List<AccessibilityWindowInfo> windows = automation.getWindows();
        List<AccessibilityNodeInfo> matches = new ArrayList<AccessibilityNodeInfo>(2);
        int[] visited = new int[] {0};
        if (windows != null && !windows.isEmpty()) {
            for (int i = 0; i < windows.size(); i++) {
                AccessibilityWindowInfo win = windows.get(i);
                if (win == null) continue;
                if (targetWin >= 0 && win.getId() != targetWin) continue;
                AccessibilityNodeInfo root = getWindowRoot(win);
                if (root != null) {
                    collectRidMatches(root, targetRid, matches, visited);
                }
            }
        } else {
            AccessibilityNodeInfo root = automation.getRootInActiveWindow();
            if (root != null && (targetWin < 0 || root.getWindowId() == targetWin)) {
                collectRidMatches(root, targetRid, matches, visited);
            }
        }
        return matches.size() == 1 ? matches.get(0) : null;
    }

    private void collectRidMatches(
        AccessibilityNodeInfo node,
        String targetRid,
        List<AccessibilityNodeInfo> matches,
        int[] visited
    ) {
        if (visited[0]++ >= MAX_NODES || matches.size() > 1) {
            return;
        }
        if (targetRid.equals(String.valueOf(node.getViewIdResourceName()))) {
            matches.add(node);
            if (matches.size() > 1) {
                return;
            }
        }
        int children = node.getChildCount();
        for (int i = 0; i < children && visited[0] < MAX_NODES && matches.size() <= 1; i++) {
            AccessibilityNodeInfo child = getChild(node, i);
            if (child != null) {
                collectRidMatches(child, targetRid, matches, visited);
            }
        }
    }

    static final class LocatedEditable {
        final AccessibilityNodeInfo node;
        final int windowId;
        final long sourceNodeId;
        final String rid;

        LocatedEditable(
            AccessibilityNodeInfo node,
            int windowId,
            long sourceNodeId,
            String rid
        ) {
            this.node = node;
            this.windowId = windowId;
            this.sourceNodeId = sourceNodeId;
            this.rid = rid != null ? rid : "";
        }
    }

    LocatedEditable locateEditableInVerifiedSubtree(AccessibilityNodeInfo verifiedRoot) {
        if (verifiedRoot == null) {
            return null;
        }
        ArrayDeque<AccessibilityNodeInfo> queue = new ArrayDeque<AccessibilityNodeInfo>();
        queue.add(verifiedRoot);
        for (int visited = 0; !queue.isEmpty() && visited < MAX_NODES; visited++) {
            AccessibilityNodeInfo cur = queue.poll();
            if (cur.isEditable()) {
                return new LocatedEditable(
                    cur,
                    cur.getWindowId(),
                    readSourceNodeId(cur),
                    cur.getViewIdResourceName()
                );
            }
            int children = cur.getChildCount();
            for (int i = 0; i < children; i++) {
                AccessibilityNodeInfo child = getChild(cur, i);
                if (child != null) {
                    queue.add(child);
                }
            }
        }
        return null;
    }

    long readSourceNodeId(AccessibilityNodeInfo node) {
        if (sourceNodeIdMethod == null) {
            return 0L;
        }
        try {
            Object val = sourceNodeIdMethod.invoke(node);
            return val instanceof Long ? (Long) val : 0L;
        } catch (Throwable ignored) {
            return 0L;
        }
    }

    private static AccessibilityNodeInfo getWindowRoot(AccessibilityWindowInfo win) {
        if (Build.VERSION.SDK_INT >= 33) {
            try {
                return win.getRoot(PREFETCH_FLAGS);
            } catch (Throwable ignored) {
            }
        }
        return win.getRoot();
    }

    private static AccessibilityNodeInfo getChild(AccessibilityNodeInfo node, int index) {
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                return node.getChild(index, PREFETCH_FLAGS);
            }
            return node.getChild(index);
        } catch (Throwable ignored) {
            try {
                return node.getChild(index);
            } catch (Throwable inner) {
                return null;
            }
        }
    }

    private static boolean isRelevantAction(int id) {
        return id == AccessibilityNodeInfo.ACTION_CLICK
            || id == AccessibilityNodeInfo.ACTION_LONG_CLICK
            || id == AccessibilityNodeInfo.ACTION_FOCUS
            || id == AccessibilityNodeInfo.ACTION_PASTE
            || id == AccessibilityNodeInfo.ACTION_SET_TEXT
            || id == AccessibilityNodeInfo.ACTION_SCROLL_FORWARD
            || id == AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD
            || id == 16908344 // ACTION_SCROLL_UP
            || id == 16908345 // ACTION_SCROLL_LEFT
            || id == 16908346 // ACTION_SCROLL_DOWN
            || id == 16908347; // ACTION_SCROLL_RIGHT
    }

    private static String safeFloat(float v) {
        if (Float.isNaN(v) || Float.isInfinite(v)) {
            return "0";
        }
        return Float.toString(v);
    }

    private static void appendOptString(StringBuilder sb, String key, CharSequence val) {
        if (val == null || val.length() == 0) {
            return;
        }
        sb.append(",\"").append(key).append("\":\"");
        Protocol.appendEscaped(sb, val);
        sb.append('"');
    }

    private static final class CapturedNode {
        final int windowId;
        final long sourceNodeId;
        final String rid;
        final AccessibilityNodeInfo node;

        CapturedNode(int windowId, long sourceNodeId, String rid, AccessibilityNodeInfo node) {
            this.windowId = windowId;
            this.sourceNodeId = sourceNodeId;
            this.rid = rid != null ? rid : "";
            this.node = node;
        }
    }

    private static final class CaptureResult {
        final String json;
        final boolean isHollow;
        final List<CapturedNode> captured;

        CaptureResult(String json, boolean isHollow, List<CapturedNode> captured) {
            this.json = json;
            this.isHollow = isHollow;
            this.captured = captured;
        }
    }
}
