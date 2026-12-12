package android.app;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.view.InputEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.util.List;

public final class UiAutomation {
    public static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;

    private UiAutomation() {}

    public AccessibilityServiceInfo getServiceInfo() { throw new RuntimeException("stub"); }
    public void setServiceInfo(AccessibilityServiceInfo info) { throw new RuntimeException("stub"); }
    public boolean clearCache() { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo findFocus(int focus) { throw new RuntimeException("stub"); }
    public boolean injectInputEvent(InputEvent event, boolean sync) {
        throw new RuntimeException("stub");
    }
    public List<AccessibilityWindowInfo> getWindows() { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo getRootInActiveWindow() { throw new RuntimeException("stub"); }
}
