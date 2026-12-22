package ai.river.pilot.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

@Composable
private fun syncPhase() =
    if (rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor == 0f) null
    else
        rememberInfiniteTransition(label = "Sync")
            .animateFloat(
                initialValue = 0f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(tween(900, easing = LinearEasing)),
                label = "Sync phase",
            )

@Composable
internal fun ComputerSyncRing(modifier: Modifier) {
    val accent = RiverPilotPalette.colors.accent
    val phase = syncPhase()
    Canvas(modifier.testTag("computer-sync-ring")) {
        val stroke = Stroke(2.dp.toPx(), cap = StrokeCap.Round)
        val radius = size.minDimension / 2f + 1.8.dp.toPx()
        drawCircle(accent.copy(alpha = 0.2f), radius, style = stroke)
        drawArc(
            accent,
            (phase?.value ?: 0f) * 360f - 90f,
            108f,
            useCenter = false,
            topLeft = center - Offset(radius, radius),
            size = Size(radius * 2, radius * 2),
            style = stroke,
        )
    }
}

/** Only a completed check in the same view can show the green finish. */
@Composable
internal fun SyncActivityLine(activity: String?, current: Boolean) {
    val busy = activity != null
    var wasBusy by remember { mutableStateOf(false) }
    val sweep = remember { Animatable(0f) }
    val finish = remember { Animatable(0f) }
    LaunchedEffect(busy, current) {
        val completed = wasBusy && !busy && current
        wasBusy = busy
        launch { sweep.animateTo(if (busy) 1f else 0f, tween(180)) }
        if (completed) {
            finish.animateTo(1f, tween(300))
            delay(460)
            finish.animateTo(0f, tween(320))
        } else {
            finish.snapTo(0f)
        }
    }
    val sweeping = busy || sweep.value > 0f
    val completing = !busy && current && finish.value > 0f
    if (!sweeping && !completing) return
    val phase = if (sweeping) syncPhase() else null
    val color = RiverPilotPalette.unread
    val success = RiverPilotPalette.success
    val indicator =
        when {
            activity != null ->
                Modifier.testTag("sync-status").semantics {
                    stateDescription = activity
                    progressBarRangeInfo = ProgressBarRangeInfo.Indeterminate
                }
            completing -> Modifier.testTag("sync-complete")
            else -> Modifier
        }
    // The conversation surface clips both edges to its own rounded corners.
    Canvas(Modifier.fillMaxWidth().height(3.dp).then(indicator)) {
        if (completing) drawRect(success, alpha = finish.value)
        if (!sweeping) return@Canvas
        val radius = size.height / 2f
        fun x(fraction: Float): Float {
            val progress = if (layoutDirection == LayoutDirection.Ltr) fraction else 1f - fraction
            return size.width * progress
        }
        fun segment(start: Float, end: Float) {
            val left = minOf(x(start), x(end))
            val right = maxOf(x(start), x(end))
            if (right - left < 1f) return
            val fade = (32.dp.toPx() / (right - left)).coerceAtMost(.28f)
            val clear = color.copy(alpha = 0f)
            drawLine(
                Brush.horizontalGradient(
                    0f to clear,
                    fade to color,
                    1f - fade to color,
                    1f to clear,
                    startX = left,
                    endX = right,
                ),
                Offset(left, radius),
                Offset(right, radius),
                size.height,
                alpha = sweep.value,
            )
        }
        if (phase == null) drawRect(color, alpha = sweep.value)
        else {
            // The leading edge accelerates ahead of its tail. A second sweep enters as it exits.
            for (index in 0..1) {
                val t = (phase.value + index) / 1.35f
                if (t >= 1f) continue
                val end = 0.44f * t + 1.14f * t * t
                segment(t * t, end)
            }
        }
    }
}
