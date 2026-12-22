package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.checksResult
import ai.river.pilot.kit.stage
import ai.river.pilot.kit.statusProblem
import androidx.annotation.StringRes
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.time.Instant
import kotlinx.coroutines.delay

internal fun openThreadPRs(rows: List<HostedPR>): Map<ThreadKey, List<DashboardPR>> =
    rows
        .filter { it.pr.state.equals("open", ignoreCase = true) }
        .groupBy({ it.threadKey }, { it.pr })
        .mapValues { (_, prs) ->
            prs.sortedByDescending { it.lastCheckedAt }.distinctBy { it.url }.sortedBy { it.url }
        }

internal enum class CheckDot(@get:StringRes val label: Int) {
    // The highest severity wins. Passing checks must not hide pending or unknown checks.
    Passed(R.string.thread_checks_passed),
    Unknown(R.string.thread_checks_unknown),
    Pending(R.string.thread_checks_pending),
    Failed(R.string.thread_checks_failed),
}

internal val DashboardPR.dot: CheckDot
    get() =
        if (isDraft == true || statusProblem != null) CheckDot.Unknown
        else
            when (checksResult) {
                "failed" -> CheckDot.Failed
                "passed" -> CheckDot.Passed
                "pending" -> CheckDot.Pending
                else -> CheckDot.Unknown
            }

internal data class ThreadPRBadge(
    val dot: CheckDot,
    val count: Int,
    val stale: Boolean,
    val description: String,
)

internal fun DashboardPR.freshUntil(): Long =
    if (checkUnavailable) 0L
    else
        runCatching { Instant.parse(lastCheckedAt).plusSeconds(120).toEpochMilli() }
            .getOrDefault(0L)

@Composable
internal fun threadPRBadge(prs: List<DashboardPR>, live: Boolean): ThreadPRBadge? {
    if (prs.isEmpty()) return null
    val until = remember(prs) { prs.minOf { it.freshUntil() } }
    val fixed = LocalDisplayTime.current
    val stale by
        produceState(!live || (fixed ?: System.currentTimeMillis()) > until, until, fixed, live) {
            value = !live || (fixed ?: System.currentTimeMillis()) > until
            if (!value && fixed == null) {
                delay((until - System.currentTimeMillis() + 1).coerceAtLeast(0))
                value = true
            }
        }
    val labels =
        prs.map { pr ->
            val stage = pr.statusProblem?.label ?: pr.stage.localizedTitle()
            val title =
                pr.number?.let { stringResource(R.string.thread_row_pr, it, stage) }
                    ?: stringResource(R.string.thread_row_pr_status, stage)
            val checks =
                if (pr.checks == "cancelled") R.string.thread_checks_cancelled else pr.dot.label
            stringResource(R.string.thread_pr_checks, title, stringResource(checks))
        }
    val summary = labels.joinToString("; ")
    return ThreadPRBadge(
        prs.maxOf { it.dot },
        prs.size,
        stale,
        if (stale) stringResource(R.string.thread_pr_stale, summary) else summary,
    )
}

internal val ThreadPRBadge.tint
    @Composable
    get() =
        when (dot) {
            CheckDot.Unknown -> RiverPilotPalette.subtle
            CheckDot.Passed -> if (stale) RiverPilotPalette.subtle else RiverPilotPalette.success
            CheckDot.Failed -> RiverPilotPalette.error
            CheckDot.Pending -> RiverPilotPalette.needsYouMark
        }

@Composable
internal fun ThreadBadges(pr: ThreadPRBadge?, waiting: Int, time: String? = null) {
    if (time == null && pr == null && waiting <= 0) return
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (pr != null) {
            val tint = pr.tint
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Icon(
                    painterResource(R.drawable.ic_pull_request),
                    null,
                    Modifier.size(14.dp).testTag("thread-pr"),
                    tint,
                )
                Spacer(
                    Modifier.size(6.dp)
                        .alpha(if (pr.stale) 0.45f else 1f)
                        .background(tint, CircleShape)
                )
                if (pr.count > 1)
                    Text(
                        if (pr.count > 99) "99+" else pr.count.toString(),
                        style = MaterialTheme.typography.labelSmall,
                    )
            }
        }
        if (waiting > 0) {
            Box(
                Modifier.clearAndSetSemantics {}
                    .defaultMinSize(minWidth = 20.dp, minHeight = 20.dp)
                    .background(RiverPilotPalette.needsYou, CircleShape)
                    .padding(horizontal = 6.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    waiting.toString(),
                    style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                    color = RiverPilotPalette.needsYouInk,
                    maxLines = 1,
                )
            }
        }
        if (time != null) {
            Text(
                time,
                style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                color = RiverPilotPalette.muted,
                maxLines = 1,
            )
        }
    }
}

@Composable
internal fun ChiefGlyph(modifier: Modifier) {
    Icon(painterResource(R.drawable.ic_chief), null, modifier, tint = RiverPilotPalette.ink)
}

@Composable
internal fun ChiefButton(unread: Boolean, joined: Boolean = false, onClick: () -> Unit) {
    val label = stringResource(R.string.sidebar_chief)
    val state = stringResource(R.string.sidebar_unread)
    HeaderButton(
        "chief-card",
        if (joined) HeaderSlot.Start else HeaderSlot.Single,
        hapticClick(action = onClick),
        modifier =
            Modifier.semantics {
                contentDescription = label
                if (unread) stateDescription = state
            },
    ) {
        Box(Modifier.size(32.dp), contentAlignment = Alignment.Center) {
            ChiefGlyph(Modifier.size(24.dp))
            if (unread)
                Spacer(
                    Modifier.align(Alignment.TopEnd)
                        .offset(x = (-1).dp, y = 1.dp)
                        .size(8.dp)
                        .background(RiverPilotPalette.unread, CircleShape)
                )
        }
    }
}

@Composable
internal fun RequestPill(count: Int, onClick: () -> Unit) {
    val label = stringResource(R.string.inbox_title)
    Surface(
        onClick,
        modifier =
            Modifier.testTag("needs-inbox-open").semantics {
                contentDescription = label
                stateDescription = count.toString()
            },
        shape = CircleShape,
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(.5.dp, MaterialTheme.colorScheme.outlineVariant),
        shadowElevation = 1.dp,
    ) {
        Row(
            Modifier.heightIn(min = 36.dp).padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Spacer(Modifier.size(8.dp).background(RiverPilotPalette.needsYou, CircleShape))
            Text(
                pluralStringResource(R.plurals.sidebar_requests, count, count),
                style = MaterialTheme.typography.labelLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Icon(
                Icons.Filled.KeyboardArrowUp,
                null,
                Modifier.size(16.dp),
                tint = RiverPilotPalette.muted,
            )
        }
    }
}
