package android.view.accessibility;

import android.graphics.Rect;

public final class AccessibilityWindowInfo {
    public static final int TYPE_APPLICATION = 1;
    public static final int TYPE_INPUT_METHOD = 2;
    public static final int TYPE_SYSTEM = 3;

    public int getId() { throw new RuntimeException("stub"); }
    public int getType() { throw new RuntimeException("stub"); }
    public int getLayer() { throw new RuntimeException("stub"); }
    public boolean isActive() { throw new RuntimeException("stub"); }
    public boolean isFocused() { throw new RuntimeException("stub"); }
    public CharSequence getTitle() { throw new RuntimeException("stub"); }
    public void getBoundsInScreen(Rect outBounds) { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo getRoot() { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo getRoot(int prefetchingStrategy) {
        throw new RuntimeException("stub");
    }
}
