package ai.river.pilot.ui

import ai.river.pilot.R
import androidx.compose.foundation.background
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.MutableFloatState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.round
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.window.layout.DisplayFeature
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import kotlin.math.roundToInt

private val minList = 340.dp
private val minDetail = 360.dp

@Composable
private fun windowFeatures(): List<DisplayFeature> {
    val context = LocalContext.current
    val layouts =
        remember(context) { WindowInfoTracker.getOrCreate(context).windowLayoutInfo(context) }
    val layout by layouts.collectAsStateWithLifecycle(initialValue = null)
    return layout?.displayFeatures.orEmpty()
}

private data class FoldLayout(
    val listWidth: Dp? = null,
    val gap: Dp = 0.dp,
    val padding: PaddingValues = PaddingValues(),
)

// WindowManager reports physical window pixels, including any banner above the panes.
private fun Density.foldLayout(
    fold: FoldingFeature,
    origin: IntOffset,
    width: Dp,
    height: Dp,
    rtl: Boolean,
    wide: Boolean,
): FoldLayout? {
    val bounds = fold.bounds
    val vertical = fold.orientation == FoldingFeature.Orientation.VERTICAL
    val before = if (vertical) (bounds.left - origin.x).toDp() else (bounds.top - origin.y).toDp()
    val after =
        if (vertical) width - (bounds.right - origin.x).toDp()
        else height - (bounds.bottom - origin.y).toDp()
    if (before <= 0.dp || after <= 0.dp) return null
    if (!vertical) {
        val padding =
            if (before >= after) PaddingValues(bottom = height - before)
            else PaddingValues(top = height - after)
        return FoldLayout(padding = padding)
    }
    val start = if (rtl) after else before
    val end = if (rtl) before else after
    if (wide && start >= minList && end >= minDetail) {
        return FoldLayout(listWidth = start, gap = bounds.width().toDp())
    }
    val padding =
        if (start >= end) PaddingValues(end = width - start) else PaddingValues(start = width - end)
    return FoldLayout(padding = padding)
}

@Composable
internal fun ThreadPanes(
    allowSplit: Boolean,
    detailOpen: Boolean,
    preferredWidth: MutableFloatState,
    features: List<DisplayFeature> = windowFeatures(),
    list: @Composable () -> Unit,
    detail: @Composable () -> Unit,
) {
    val fold = features.filterIsInstance<FoldingFeature>().firstOrNull { it.isSeparating }
    var origin by remember { mutableStateOf(IntOffset.Zero) }
    val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val density = LocalDensity.current
    BoxWithConstraints(
        Modifier.fillMaxSize().onGloballyPositioned { origin = it.positionInWindow().round() }
    ) {
        val wide = allowSplit && maxWidth >= 840.dp
        val seam = fold?.let { density.foldLayout(it, origin, maxWidth, maxHeight, rtl, wide) }
        val adjustable = wide && seam == null
        val split = adjustable || seam?.listWidth != null
        val padding = seam?.padding ?: PaddingValues()
        val range = minList.value..(maxWidth - RiverPilotMetrics.touchTarget - minDetail).value
        val default = (maxWidth * 0.4f).coerceIn(minList, 420.dp)
        fun width() = (preferredWidth.floatValue.takeIf { it > 0 } ?: default.value).coerceIn(range)

        // Keep each pane at one call site through resize and posture changes.
        Row(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)) {
            if (split || !detailOpen) {
                Box(
                    if (split) Modifier.width(seam?.listWidth ?: width().dp)
                    else Modifier.fillMaxSize()
                ) {
                    list()
                }
            }
            if (adjustable) {
                val feedback = LocalHapticFeedback.current
                fun resize(next: Float) {
                    if (next == width()) return
                    if (next == range.start || next == range.endInclusive) {
                        feedback.performHapticFeedback(HapticFeedbackType.SegmentTick)
                    }
                    preferredWidth.floatValue = next
                }
                SplitDivider(
                    width(),
                    range,
                    rtl,
                    onResize = ::resize,
                    onDrag = { delta -> resize((width() + delta).coerceIn(range)) },
                )
            } else if (split && seam != null) {
                Spacer(Modifier.width(seam.gap))
            }
            if (detailOpen || split) {
                Box(
                    Modifier.weight(1f).fillMaxSize().testTag("detail-pane"),
                    contentAlignment = Alignment.Center,
                ) {
                    detail()
                }
            }
        }
    }
}

@Composable
private fun SplitDivider(
    width: Float,
    range: ClosedFloatingPointRange<Float>,
    rtl: Boolean,
    onResize: (Float) -> Unit,
    onDrag: (Float) -> Unit,
) {
    val label = stringResource(R.string.wide_list_width)
    val value = stringResource(R.string.wide_list_width_value, width.roundToInt())
    val density = LocalDensity.current.density
    var focused by remember { mutableStateOf(false) }
    fun resize(target: Float): Boolean {
        if (!target.isFinite()) return false
        val next = target.coerceIn(range)
        if (next == width) return false
        onResize(next)
        return true
    }
    val step = if (rtl) -20f else 20f
    Box(
        Modifier.width(RiverPilotMetrics.touchTarget)
            .fillMaxHeight()
            .testTag("split-divider")
            .semantics {
                contentDescription = label
                stateDescription = value
                progressBarRangeInfo = ProgressBarRangeInfo(width, range)
                setProgress { resize(it) }
            }
            .onKeyEvent { event ->
                event.type == KeyEventType.KeyDown &&
                    when (event.key) {
                        Key.DirectionLeft -> resize(width - step)
                        Key.DirectionRight -> resize(width + step)
                        else -> false
                    }
            }
            .onFocusChanged { focused = it.isFocused }
            .focusable()
            .draggable(
                state = rememberDraggableState { onDrag(it / density) },
                orientation = Orientation.Horizontal,
                reverseDirection = rtl,
            ),
        contentAlignment = Alignment.Center,
    ) {
        VerticalDivider(color = RiverPilotPalette.border)
        val color = if (focused) MaterialTheme.colorScheme.primary else RiverPilotPalette.muted
        Spacer(Modifier.size(4.dp, 36.dp).background(color, CircleShape))
    }
}
