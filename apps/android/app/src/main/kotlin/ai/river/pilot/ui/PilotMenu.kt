package ai.river.pilot.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutLinearInEasing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.lerp
import androidx.compose.ui.graphics.Outline
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.toRect
import androidx.compose.ui.util.lerp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties

/** Insets from the touch target to the painted control. */
internal enum class MenuButton(val inset: Dp) {
    Pill(0.dp),
    Icon(4.dp),
    Attach((RiverPilotMetrics.touchTarget - 38.dp) / 2),
    Header(headerInset),
    Joined(headerInset);

    fun bounds(anchor: IntRect, density: Density, direction: LayoutDirection): IntRect = with(density) {
        val pad = inset.roundToPx()
        val start = if (this@MenuButton == Joined) 1.dp.roundToPx() else pad
        val rtl = direction == LayoutDirection.Rtl
        IntRect(anchor.left + (if (rtl) pad else start), anchor.top + pad,
            anchor.right - (if (rtl) start else pad), anchor.bottom - pad)
    }
}

/** A button grows over itself. A context menu still opens beside its source. */
internal data class MenuPosition(
    val gap: Int,
    val margin: Int,
    val insets: IntRect,
    val button: MenuButton? = null,
    val density: Density = Density(1f),
    val container: IntSize? = null,
    val onButton: (IntRect) -> Unit = {},
    val onOrigin: (TransformOrigin) -> Unit = {},
) : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect,
        windowSize: IntSize,
        layoutDirection: LayoutDirection,
        popupContentSize: IntSize,
    ): IntOffset {
        // Popup can report just the visible frame. The anchor and safe insets
        // are in full window coordinates, so don't subtract the bars twice.
        val window = container ?: windowSize
        val right = window.width - insets.right - popupContentSize.width
        val bottom = window.height - insets.bottom - popupContentSize.height
        val trigger = button?.bounds(anchorBounds, density, layoutDirection) ?: anchorBounds
        val start = trigger.left - margin
        val end = trigger.right + margin - popupContentSize.width
        val x =
            if (layoutDirection == LayoutDirection.Ltr) {
                if (start <= right) start else end
            } else if (end >= insets.left) end else start
        val below = (if (button == null) trigger.bottom + gap else trigger.top) - margin
        val above = (if (button == null) trigger.top - gap else trigger.bottom) + margin - popupContentSize.height
        val y =
            when {
                below <= bottom -> below
                above >= insets.top -> above
                below - bottom <= insets.top - above -> bottom
                else -> insets.top
            }
        val offset =
            IntOffset(
                x.coerceIn(insets.left, maxOf(insets.left, right)),
                y.coerceIn(insets.top, maxOf(insets.top, bottom)),
            )
        if (button != null) {
            onButton(trigger.translate(IntOffset(-offset.x - margin, -offset.y - margin)))
            return offset
        }
        // Project the button center onto the final card, excluding the shadow padding.
        // A tall menu may overlap the anchor instead of fitting above or below it.
        val center = anchorBounds.center - offset
        fun fraction(point: Int, size: Int) =
            ((point - margin).toFloat() / (size - 2 * margin).coerceAtLeast(1)).coerceIn(0f, 1f)
        onOrigin(
            TransformOrigin(
                fraction(center.x, popupContentSize.width),
                fraction(center.y, popupContentSize.height),
            )
        )
        return offset
    }
}

private class MenuPage(val width: Dp, val key: Any?, val content: @Composable () -> Unit)

@Composable
internal fun PilotMenu(
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    modifier: Modifier = Modifier,
    width: Dp = 266.dp,
    page: Any? = null,
    source: MenuButton = MenuButton.Pill,
    button: (@Composable () -> Unit)? = null,
    content: @Composable () -> Unit,
) {
    // Keep the last page (including its width) during exit, even if the caller
    // already cleared its submenu state. Actions still run on the tap, not after exit.
    var lastPage by remember { mutableStateOf<MenuPage?>(null) }
    val shown = if (expanded) MenuPage(width, page, content) else lastPage
    if (expanded) SideEffect { lastPage = shown }
    if (button == null && shown == null) return
    val reveal = remember { Animatable(0f) }
    if (button != null) {
        // Popup takes the bounds of its immediate parent. Keep that parent exactly
        // the size of the trigger, even inside a weighted toolbar slot.
        Box {
            Box(Modifier.graphicsLayer { alpha = (1f - reveal.value * 3f).coerceAtLeast(0f) }
                .then(if (shown != null) Modifier.clearAndSetSemantics {} else Modifier)) { button() }
            if (shown != null) MenuWindow(expanded, onDismissRequest, modifier, shown, reveal.asState(), source)
        }
    } else if (shown != null) {
        MenuWindow(expanded, onDismissRequest, modifier, shown, reveal.asState(), null)
    }
    if (shown == null) return
    LaunchedEffect(expanded) {
        if (expanded) {
            reveal.animateTo(1f, tween(durationMillis = 230, easing = LinearOutSlowInEasing))
        } else {
            reveal.animateTo(0f, tween(durationMillis = 180, easing = FastOutLinearInEasing))
            lastPage = null
        }
    }
}

@Composable
private fun MenuWindow(
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    modifier: Modifier,
    shown: MenuPage,
    reveal: State<Float>,
    source: MenuButton?,
) {
    val density = LocalDensity.current
    val direction = LocalLayoutDirection.current
    val window = LocalWindowInfo.current.containerSize
    val safe = WindowInsets.safeDrawing
    // The popup window clips its children, so leave room inside it for the shadow.
    val margin = if (source != null) 8.dp else 12.dp
    val insets =
        IntRect(
            safe.getLeft(density, direction),
            safe.getTop(density),
            safe.getRight(density, direction),
            safe.getBottom(density),
        )
    val maxWidth =
        with(density) { (window.width - insets.left - insets.right).coerceAtLeast(0).toDp() }
    val maxHeight =
        with(density) { (window.height - insets.top - insets.bottom).coerceAtLeast(0).toDp() }
    val origin = remember { mutableStateOf(TransformOrigin.Center) }
    var bounds by remember { mutableStateOf(IntRect.Zero) }
    val position = remember(density, insets, window, source) {
        with(density) {
            MenuPosition(6.dp.roundToPx(), margin.roundToPx(), insets, source, density, container = window,
                onButton = { bounds = it }, onOrigin = { origin.value = it })
        }
    }
    Popup(
        popupPositionProvider = position,
        onDismissRequest = { if (expanded) onDismissRequest() },
        properties = PopupProperties(focusable = expanded),
    ) {
        CompositionLocalProvider(LocalDensity provides density) {
            // A second tap on the button must not select the row opening over it.
            val interactive = expanded && (source == null || reveal.value == 1f)
            Box(
                Modifier.widthIn(max = maxWidth)
                    .heightIn(max = maxHeight)
                    .pointerInput(expanded, onDismissRequest) {
                        if (expanded) detectTapGestures { onDismissRequest() }
                    }
                    .then(if (interactive) Modifier else Modifier.clearAndSetSemantics {})
                    .padding(margin)
            ) {
                // A submenu resets its scroll position, not the window's entrance animation.
                key(shown.key) {
                    if (source == null) {
                        PilotMenuSurface(
                            modifier.width(shown.width).graphicsLayer {
                                transformOrigin = origin.value
                                scaleX = 0.16f + 0.84f * reveal.value
                                scaleY = scaleX
                                alpha = (reveal.value * 1.8f).coerceAtMost(1f)
                            },
                            content = shown.content,
                        )
                    } else {
                        val progress = reveal.value
                        val width = maxOf(shown.width, with(density) { bounds.width.toDp() })
                        PilotMenuSurface(
                            modifier.width(width).graphicsLayer { alpha = (progress * 3f).coerceAtMost(1f) },
                            content = shown.content,
                            shape = MenuOutline(bounds, source, progress),
                            rowAlpha = ((progress - 0.35f) / 0.65f).coerceIn(0f, 1f),
                        )
                    }
                }
                if (!interactive)
                    Box(Modifier.matchParentSize().pointerInput(Unit) { detectTapGestures {} })
            }
        }
    }
}

// Clip a full-size layout rather than scaling glyphs, reflowing text or moving hit targets.
internal data class MenuOutline(val start: IntRect, val source: MenuButton, val progress: Float) : Shape {
    override fun createOutline(size: Size, layoutDirection: LayoutDirection, density: Density): Outline {
        if (start.isEmpty) return Outline.Rectangle(Rect.Zero)
        val bounds = lerp(start.toRect(), Rect(0f, 0f, size.width, size.height), progress)
        val radius = minOf(start.height, start.width) / 2f
        val end = with(density) { 20.dp.toPx() }
        val outer = CornerRadius(lerp(radius, end, progress))
        val inner = if (source == MenuButton.Joined) CornerRadius(lerp(with(density) { 8.dp.toPx() }, end, progress)) else outer
        val left = if (layoutDirection == LayoutDirection.Ltr) inner else outer
        val right = if (layoutDirection == LayoutDirection.Ltr) outer else inner
        val rect = RoundRect(bounds, left, right, right, left)
        // The rounded border fast path assumes the outline fills the entire layer.
        return if (progress == 1f) Outline.Rounded(rect) else Outline.Generic(Path().apply { addRoundRect(rect) })
    }
}

@Composable
internal fun PilotMenuSurface(modifier: Modifier, shape: Shape = RoundedCornerShape(20.dp), rowAlpha: Float = 1f, content: @Composable () -> Unit) {
    Surface(
        modifier = modifier,
        shape = shape,
        color = RiverPilotPalette.card,
        contentColor = RiverPilotPalette.ink,
        border = if (shape is MenuOutline && shape.progress < 1f) null else BorderStroke(0.5.dp, RiverPilotPalette.border),
        shadowElevation = 6.dp,
    ) {
        Column(Modifier.graphicsLayer { alpha = rowAlpha }.verticalScroll(rememberScrollState()).padding(vertical = 6.dp)) {
            content()
        }
    }
}
