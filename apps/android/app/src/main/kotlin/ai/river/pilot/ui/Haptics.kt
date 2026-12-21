package ai.river.pilot.ui

import androidx.compose.runtime.Composable
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback

/** Attach the tick to the action, not to state that a remote update can also change. */
@Composable
internal fun hapticClick(
    type: HapticFeedbackType = HapticFeedbackType.VirtualKey,
    action: () -> Unit,
): () -> Unit {
    val feedback = LocalHapticFeedback.current
    return {
        feedback.performHapticFeedback(type)
        action()
    }
}

@Composable
internal fun foldClick(expanded: Boolean, toggle: () -> Unit): () -> Unit =
    hapticClick(if (expanded) HapticFeedbackType.ToggleOff else HapticFeedbackType.ToggleOn, toggle)
