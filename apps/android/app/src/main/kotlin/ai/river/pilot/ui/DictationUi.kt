package ai.river.pilot.ui

import ai.river.pilot.R
import android.os.SystemClock
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.withInfiniteAnimationFrameMillis
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlin.math.PI
import kotlin.math.exp
import kotlin.math.sin
import kotlinx.coroutines.delay

@Composable
internal fun DictationButton(voice: DictationControls) {
    val context = LocalContext.current
    val haptic = LocalHapticFeedback.current
    val direction = LocalLayoutDirection.current
    val current = voice.session
    val enabled = current?.canFinish != false
    BackHandler(enabled = current != null) { current?.cancel() }
    // Keep the same pointer target as the controls around it change. Start on down so a
    // long press captures the first words too, not just speech after the long-press timeout.
    Box(
        Modifier.size(RiverPilotMetrics.touchTarget)
            .clip(CircleShape)
            .testTag(if (current == null) "dictate" else "dictation-done")
            .clickable(enabled = enabled, role = Role.Button) {
                if (current == null) {
                    val canRecord = voice.canPress(context)
                    voice.begin()
                    if (canRecord && voice.session != null) {
                        haptic.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate)
                    }
                } else {
                    voice.doneTapAt = SystemClock.uptimeMillis()
                    haptic.performHapticFeedback(HapticFeedbackType.GestureEnd)
                    current.finish()
                }
            }
            .pointerInput(voice, direction) {
                awaitEachGesture {
                    val down = awaitFirstDown()
                    // Leave the first permission request to the ordinary click on up. Opening
                    // Android’s permission dialog during a press would cancel the gesture.
                    if (voice.session != null || !voice.canPress(context)) return@awaitEachGesture
                    down.consume()
                    // The mic replaces Done in place. Don't reopen it on the second tap.
                    val done = voice.doneTapAt
                    voice.doneTapAt = null
                    if (
                        done != null &&
                            SystemClock.uptimeMillis() - done <
                                viewConfiguration.doubleTapTimeoutMillis
                    )
                        return@awaitEachGesture
                    voice.begin(pressed = true)
                    val session = voice.session ?: return@awaitEachGesture
                    haptic.performHapticFeedback(HapticFeedbackType.GestureThresholdActivate)
                    while (true) {
                        val change =
                            awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                        val delta = change.position.x - down.position.x
                        val towardStart = if (direction == LayoutDirection.Ltr) -delta else delta
                        if (change.isConsumed || towardStart >= 64.dp.toPx()) {
                            session.cancel()
                            haptic.performHapticFeedback(HapticFeedbackType.Reject)
                            break
                        }
                        change.consume()
                        if (!change.pressed) {
                            val held =
                                change.uptimeMillis - down.uptimeMillis >=
                                    viewConfiguration.longPressTimeoutMillis
                            if (held && voice.session === session && session.canFinish) {
                                haptic.performHapticFeedback(HapticFeedbackType.GestureEnd)
                            }
                            session.release(held)
                            break
                        }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        if (current == null)
            Icon(
                painterResource(R.drawable.ic_dictate),
                stringResource(R.string.dictation_mic),
                Modifier.size(38.dp)
                    .background(ConversationColors.control, CircleShape)
                    .padding(8.dp),
            )
        else {
            val colors = MaterialTheme.colorScheme
            Icon(
                Icons.Filled.Check,
                stringResource(R.string.dictation_done),
                Modifier.size(40.dp)
                    .background(if (enabled) colors.primary else colors.surfaceVariant, CircleShape)
                    .padding(9.dp),
                tint = if (enabled) colors.onPrimary else colors.onSurfaceVariant,
            )
        }
    }
}

@Composable
internal fun DictationProblem(problem: Int, voice: DictationControls) {
    val context = LocalContext.current
    Row(Modifier.padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(
            stringResource(problem),
            Modifier.weight(1f).testTag("dictation-problem").semantics {
                liveRegion = LiveRegionMode.Polite
            },
            style = MaterialTheme.typography.bodySmall,
        )
        if (problem == R.string.dictation_permission) {
            TextButton(onClick = { voice.openSettings(context) }) {
                Text(stringResource(R.string.dictation_settings))
            }
        }
    }
}

@Composable
internal fun DictationPreview(session: Recording, compact: Boolean) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        IconButton(
            onClick = hapticClick(HapticFeedbackType.Reject) { session.cancel() },
            modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("dictation-cancel"),
        ) {
            Icon(Icons.Filled.Close, stringResource(R.string.dictation_cancel))
        }
        Column(
            Modifier.weight(1f).heightIn(min = RiverPilotMetrics.touchTarget),
            verticalArrangement = Arrangement.Center,
        ) {
            if (compact) DictationMeter(session)
            Text(
                session.finalText
                    ?: when {
                        session.finishing -> stringResource(R.string.dictation_finishing)
                        session.startedAt == null -> stringResource(R.string.dictation_starting)
                        session.partial.isNotEmpty() -> session.partial
                        session.pressed ->
                            stringResource(
                                if (LocalLayoutDirection.current == LayoutDirection.Rtl)
                                    R.string.dictation_slide_right
                                else R.string.dictation_slide_left
                            )
                        else -> stringResource(R.string.dictation_listening)
                    },
                Modifier.testTag("dictation-preview"),
                maxLines = 1,
                overflow = TextOverflow.StartEllipsis,
            )
        }
    }
}

@Composable
internal fun DictationMeter(session: Recording) {
    val start = session.startedAt ?: return
    if (session.finishing || session.finalText != null) return
    val red = MaterialTheme.colorScheme.error
    val scale = rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor ?: 1f
    var phase by remember(session) { mutableFloatStateOf(0f) }
    val fixed = LocalDisplayTime.current
    var level by remember(session) { mutableFloatStateOf(if (fixed == null) 0f else session.level) }
    if (scale > 0f && fixed == null) {
        LaunchedEffect(session, scale) {
            var previous = withInfiniteAnimationFrameMillis { it }
            while (true) {
                withInfiniteAnimationFrameMillis { now ->
                    val elapsed = (now - previous).toFloat()
                    previous = now
                    phase = (phase + elapsed / (900f * scale)) % 1f
                    val target = session.level
                    val response = if (target > level) 45f else 160f
                    level += (target - level) * (1f - exp(-elapsed / response))
                }
            }
        }
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Canvas(Modifier.size(8.dp)) { drawCircle(red) }
        ElapsedTime(start)
        // Only this layer reads per-frame state. A small listening wave continues even
        // on recognizers that never report RMS; speech increases its amplitude.
        Canvas(Modifier.weight(1f).height(24.dp).graphicsLayer()) {
            if (scale == 0f) return@Canvas
            val angle = phase * 2 * PI
            val speech = level
            val gap = 5.dp.toPx()
            val count = minOf(13, (size.width / gap).toInt())
            repeat(count) { bar ->
                val x = (bar + 0.5f) * gap
                val wave = 0.65f + 0.35f * sin(angle - bar * 0.8).toFloat()
                val amplitude = 0.06f + speech * (0.22f + (bar * 3 % 5) * 0.03f)
                val half = 1.dp.toPx() + size.height * amplitude * wave
                drawLine(
                    red,
                    Offset(x, center.y - half),
                    Offset(x, center.y + half),
                    2.5.dp.toPx(),
                    StrokeCap.Round,
                )
            }
        }
    }
}

@Composable
private fun ElapsedTime(start: Long) {
    val fixed = LocalDisplayTime.current
    val seconds by
        produceState(if (fixed == null) 0L else (fixed - start) / 1000, start, fixed) {
            if (fixed != null) return@produceState
            while (true) {
                val elapsed = SystemClock.elapsedRealtime() - start
                value = elapsed / 1000
                delay(1000 - elapsed % 1000)
            }
        }
    Text(
        "${seconds / 60}:${(seconds % 60).toString().padStart(2, '0')}",
        style = MaterialTheme.typography.labelLarge,
        maxLines = 1,
    )
}
