package android.view.accessibility;

import android.graphics.Rect;
import android.os.Bundle;
import java.util.List;

public class AccessibilityNodeInfo {
    public static final int FOCUS_INPUT = 1;
    public static final int ACTION_FOCUS = 1;
    public static final int ACTION_CLICK = 16;
    public static final int ACTION_LONG_CLICK = 32;
    public static final int ACTION_SCROLL_FORWARD = 4096;
    public static final int ACTION_SCROLL_BACKWARD = 8192;
    public static final int ACTION_PASTE = 32768;
    public static final int ACTION_SET_SELECTION = 131072;
    public static final int ACTION_SET_TEXT = 2097152;

    public static final String ACTION_ARGUMENT_SELECTION_START_INT =
        "ACTION_ARGUMENT_SELECTION_START_INT";
    public static final String ACTION_ARGUMENT_SELECTION_END_INT =
        "ACTION_ARGUMENT_SELECTION_END_INT";
    public static final String ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE =
        "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE";

    public int getWindowId() { throw new RuntimeException("stub"); }
    public int getChildCount() { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo getChild(int index) { throw new RuntimeException("stub"); }
    public AccessibilityNodeInfo getChild(int index, int prefetchingStrategy) {
        throw new RuntimeException("stub");
    }
    public CharSequence getPackageName() { throw new RuntimeException("stub"); }
    public CharSequence getClassName() { throw new RuntimeException("stub"); }
    public String getViewIdResourceName() { throw new RuntimeException("stub"); }
    public CharSequence getText() { throw new RuntimeException("stub"); }
    public CharSequence getContentDescription() { throw new RuntimeException("stub"); }
    public CharSequence getHintText() { throw new RuntimeException("stub"); }
    public CharSequence getStateDescription() { throw new RuntimeException("stub"); }
    public boolean isShowingHintText() { throw new RuntimeException("stub"); }
    public int getTextSelectionStart() { throw new RuntimeException("stub"); }
    public int getTextSelectionEnd() { throw new RuntimeException("stub"); }
    public Bundle getExtras() { throw new RuntimeException("stub"); }
    public void getBoundsInScreen(Rect outBounds) { throw new RuntimeException("stub"); }
    public boolean isVisibleToUser() { throw new RuntimeException("stub"); }
    public boolean isEnabled() { throw new RuntimeException("stub"); }
    public boolean isClickable() { throw new RuntimeException("stub"); }
    public boolean isLongClickable() { throw new RuntimeException("stub"); }
    public boolean isEditable() { throw new RuntimeException("stub"); }
    public boolean isFocusable() { throw new RuntimeException("stub"); }
    public boolean isFocused() { throw new RuntimeException("stub"); }
    public boolean isCheckable() { throw new RuntimeException("stub"); }
    public boolean isChecked() { throw new RuntimeException("stub"); }
    public boolean isSelected() { throw new RuntimeException("stub"); }
    public boolean isScrollable() { throw new RuntimeException("stub"); }
    public boolean isPassword() { throw new RuntimeException("stub"); }
    public boolean isHeading() { throw new RuntimeException("stub"); }
    public boolean performAction(int action) { throw new RuntimeException("stub"); }
    public boolean performAction(int action, Bundle arguments) {
        throw new RuntimeException("stub");
    }
    public List<AccessibilityAction> getActionList() { throw new RuntimeException("stub"); }
    public RangeInfo getRangeInfo() { throw new RuntimeException("stub"); }

    public static final class AccessibilityAction {
        public int getId() { throw new RuntimeException("stub"); }
    }

    public static final class RangeInfo {
        public int getType() { throw new RuntimeException("stub"); }
        public float getMin() { throw new RuntimeException("stub"); }
        public float getMax() { throw new RuntimeException("stub"); }
        public float getCurrent() { throw new RuntimeException("stub"); }
    }
}
