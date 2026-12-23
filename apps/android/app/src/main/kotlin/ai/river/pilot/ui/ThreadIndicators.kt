package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadWait
import ai.river.pilot.kit.mark
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.delay

/**
 * Only a link the hub reports quiet for 15 seconds is silent. Do not infer this from phone
 * connectivity.
 */
@Composable
internal fun RiverPilotThread.ownerSilent(since: String?): Boolean {
    if (status != ThreadStatus.Running || since == null) return false
    val threshold =
        remember(since) {
            runCatching { Instant.parse(since).plusSeconds(15).toEpochMilli() }.getOrNull()
        } ?: return false
    LocalDisplayTime.current?.let {
        return it >= threshold
    }
    return key(threshold) {
        val silent by
            produceState(System.currentTimeMillis() >= threshold) {
                delay(threshold - System.currentTimeMillis())
                value = true
            }
        silent
    }
}

@Composable
internal fun ThreadRow.displayMark(since: String?, live: Boolean): ThreadMark =
    thread.mark(alerts, childWork, thread.ownerSilent(since), live)

/**
 * Same metadata in the list and the open thread. A reminder on a standing thread doesn't stop work.
 */
@Composable
internal fun RiverPilotThread.markLabel(
    mark: ThreadMark,
    alerts: Int,
    waitingOn: ThreadWait?,
    connection: String? = null,
): String {
    val tools = runningTools.orEmpty().size
    val wake = indicator?.sleepUntil
    val label =
        when {
            mark == ThreadMark.Cached && connection != null -> connection
            mark == ThreadMark.Waiting && status == ThreadStatus.Idle ->
                pluralStringResource(R.plurals.thread_alert_count, alerts, alerts)
            mark == ThreadMark.Sleeping && wake != null ->
                stringResource(R.string.thread_sleep_until, wakeTime(wake))
            (mark == ThreadMark.Armed || mark == ThreadMark.Cooldown) && wake != null ->
                stringResource(R.string.thread_next_tick, mark.localizedLabel(), wakeTime(wake))
            mark == ThreadMark.Running && waitingOnTools == true && tools > 0 ->
                pluralStringResource(R.plurals.thread_wait_tools, tools, tools)
            status == ThreadStatus.Delegating &&
                waitingOn != null &&
                (mark == ThreadMark.Delegating ||
                    mark == ThreadMark.Ready ||
                    mark == ThreadMark.Blocked) ->
                if (waitingOn.more == 0)
                    stringResource(R.string.thread_wait_target, waitingOn.firstTitle)
                else
                    pluralStringResource(
                        R.plurals.thread_wait_targets,
                        waitingOn.more,
                        waitingOn.firstTitle,
                        waitingOn.more,
                    )
            mark == ThreadMark.WorkLeft -> waitingForLabel(waitingOn)
            status == ThreadStatus.Idle && mark == ThreadMark.Delegating ->
                stringResource(R.string.thread_wait_delegated)
            mark == ThreadMark.Quiet && delegation == "finished" ->
                stringResource(R.string.conversation_finished)
            else -> mark.localizedLabel()
        }
    return listOfNotNull(
            label,
            stringResource(R.string.sidebar_unread).takeIf { unread && mark != ThreadMark.Unread },
            if ((isPersistent || indicator?.persistent == true) && mark !in persistentMarks)
                stringResource(R.string.thread_persistent)
            else null,
            if (indicator?.pending == true && wake != null)
                stringResource(R.string.thread_sleep_pending, wakeTime(wake))
            else null,
            indicator?.reminderAt?.let { stringResource(R.string.thread_reminder, wakeTime(it)) },
            indicator?.hold?.let { stringResource(R.string.thread_hold, it) },
        )
        .joinToString(if (mark == ThreadMark.Cached) ", " else " · ")
}

@Composable
private fun RiverPilotThread.waitingForLabel(waitingOn: ThreadWait?): String {
    val waiting = indicator?.waitingFor
    val said = waiting?.text
    return when {
        waiting?.thread != null && waitingOn != null ->
            stringResource(R.string.thread_wait_target, waitingOn.firstTitle)
        said != null -> stringResource(R.string.thread_wait_text, said)
        waiting?.thread == null && waiting?.prs.orEmpty().isNotEmpty() ->
            stringResource(
                R.string.thread_wait_merge,
                waiting?.prs.orEmpty().joinToString { "#$it" },
            )
        else -> ThreadMark.WorkLeft.localizedLabel()
    }
}

private val persistentMarks = setOf(ThreadMark.Armed, ThreadMark.Cooldown, ThreadMark.Paused)

private fun wakeTime(at: String): String =
    runCatching {
            DateTimeFormatter.ofLocalizedDateTime(FormatStyle.SHORT)
                .withZone(ZoneId.systemDefault())
                .format(Instant.parse(at))
        }
        .getOrDefault(at)

@Composable
internal fun RiverPilotThread.badgeLabels(important: Boolean = false): String? =
    listOfNotNull(
            if (important) stringResource(R.string.thread_important) else null,
            if (delegate == true) stringResource(R.string.sidebar_chief) else null,
            if (indicator?.privateThread == true) stringResource(R.string.thread_private) else null,
            if (indicator?.published == true) stringResource(R.string.thread_published) else null,
            if (role?.kind == "reviewer") stringResource(R.string.thread_reviewer) else null,
            if (placement == Placement.Backlog) stringResource(R.string.sidebar_backlog) else null,
            if (placement == Placement.Retired) stringResource(R.string.sidebar_retired) else null,
        )
        .joinToString(", ")
        .ifEmpty { null }

@Composable
internal fun ThreadFlags(thread: RiverPilotThread, important: Boolean = false) {
    if (important) ImportantGlyph(Modifier.padding(end = 4.dp).size(15.dp))
    if (thread.delegate == true) ChiefGlyph(Modifier.padding(end = 5.dp).size(17.dp))
    val icon = Modifier.padding(end = 4.dp).size(15.dp)
    if (thread.indicator?.privateThread == true) ThreadIcon(lock, icon)
    if (thread.indicator?.published == true) ThreadIcon(broadcast, icon)
}

@Composable
internal fun ImportantGlyph(modifier: Modifier) {
    val color = RiverPilotPalette.needsYouMark
    val glyph = remember { PathParser().parsePathString(star).toPath() }
    Canvas(modifier) {
        scale(size.minDimension / 16f, pivot = Offset.Zero) { drawPath(glyph, color) }
    }
}

/** Every computer is remote from the phone. The slash distinguishes offline without colour. */
@Composable
internal fun ComputerMark(name: String, live: Boolean, syncing: Boolean) {
    val tint =
        when {
            live ->
                Color.hsl(
                    (name.fold(0) { hue, char -> (hue * 31 + char.code) % 360 } + 25) % 360f,
                    0.55f,
                    0.45f,
                )
            syncing -> RiverPilotPalette.unread
            else -> RiverPilotPalette.error
        }
    Canvas(Modifier.padding(end = 4.dp).size(12.dp)) {
        val unit = size.minDimension / 16f
        for (y in listOf(2.5f, 9f)) {
            drawRoundRect(
                tint,
                Offset(2.5f * unit, y * unit),
                Size(11 * unit, 4.5f * unit),
                CornerRadius(unit),
                style = Stroke(1.3f * unit),
            )
            drawCircle(tint, 0.9f * unit, Offset(5 * unit, (y + 2.25f) * unit))
        }
        if (!live && !syncing)
            drawLine(tint, Offset(2 * unit, 14 * unit), Offset(14 * unit, 2 * unit), 1.3f * unit)
    }
}

@Composable
internal fun ThreadIcon(path: String, modifier: Modifier) {
    val color = RiverPilotPalette.ink
    val glyph =
        remember(path) {
            PathParser().parsePathString(path).toPath().apply { fillType = PathFillType.EvenOdd }
        }
    Canvas(modifier) {
        scale(size.minDimension / 16f, pivot = Offset.Zero) { drawPath(glyph, color) }
    }
}

private const val star =
    "M8 1.2l2.06 4.18 4.61.67-3.34 3.25.79 4.59L8 11.72 3.88 13.89l.79-4.59L1.33 6.05l4.61-.67Z"
private const val lock =
    "M5 7V5a3 3 0 0 1 6 0v2h1a1.5 1.5 0 0 1 1.5 1.5v5A1.5 1.5 0 0 1 12 15H4a1.5 1.5 0 0 1-1.5-1.5v-5A1.5 1.5 0 0 1 4 7h1ZM6.5 7h3V5a1.5 1.5 0 0 0-3 0v2ZM7.4 11.58a1.15 1.15 0 1 1 1.2 0v1.52h-1.2v-1.52Z"
private const val broadcast =
    "M8 6.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3ZM7.2 10.2h1.6v3.6a.8.8 0 0 1-1.6 0v-3.6ZM5.88 5.88a3 3 0 0 0 0 4.24.65.65 0 1 1-.92.92 4.3 4.3 0 0 1 0-6.08.65.65 0 1 1 .92.92ZM10.12 5.88a.65.65 0 1 1 .92-.92 4.3 4.3 0 0 1 0 6.08.65.65 0 1 1-.92-.92 3 3 0 0 0 0-4.24ZM4.18 4.18a5.4 5.4 0 0 0 0 7.64.65.65 0 1 1-.92.92 6.7 6.7 0 0 1 0-9.48.65.65 0 1 1 .92.92ZM11.82 4.18a.65.65 0 1 1 .92-.92 6.7 6.7 0 0 1 0 9.48.65.65 0 1 1-.92-.92 5.4 5.4 0 0 0 0-7.64Z"

// GitHub mark, as in the desktop's ThreadPullRequests.tsx (Bootstrap Icons).
// SPDX-SnippetBegin
// SPDX-SnippetCopyrightText: GitHub Inc.
// SPDX-SnippetCopyrightText: Copyright (c) 2019-2024 The Bootstrap Authors
// SPDX-License-Identifier: MIT
internal const val githubMark =
    "M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.65 7.65 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"
// SPDX-SnippetEnd
