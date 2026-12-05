package ai.river.pilot.ui

import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

internal enum class OverviewState(private val label: String) {
    NeedsYou("need you"),
    Stopped("stopped"),
    Working("working"),
    Finished("finished"),
    Quiet("quiet");

    fun phrase(count: Int) = if (this == NeedsYou && count == 1) "1 needs you" else "$count $label"

    val color: Color
        @Composable
        get() =
            when (this) {
                NeedsYou -> RiverPilotPalette.needsYou
                Stopped -> RiverPilotPalette.error
                Working -> RiverPilotPalette.ink
                Finished -> RiverPilotPalette.unread
                Quiet -> RiverPilotPalette.quiet
            }
}

/**
 * The overview groups a computer's sidebar by activity. Its rows retain their individual status
 * marks.
 */
internal val ThreadRow.overviewState: OverviewState
    get() =
        when {
            attention == Attention.Waiting -> OverviewState.NeedsYou
            thread.status == ThreadStatus.Failed || thread.status == ThreadStatus.Disconnected ->
                OverviewState.Stopped
            attention == Attention.Running -> OverviewState.Working
            attention == Attention.Unread -> OverviewState.Finished
            else -> OverviewState.Quiet
        }

@Composable
internal fun ThreadOverview(placement: Placement, counts: Map<OverviewState, Int>) {
    val total = counts.values.sum()
    val parts = remember(counts) { counts.entries.sortedBy { it.key.ordinal } }
    Column(
        Modifier.fillMaxWidth()
            .padding(horizontal = RiverPilotMetrics.pageMargin)
            .padding(top = 8.dp, bottom = 22.dp)
            .testTag("thread-overview")
            .semantics(mergeDescendants = true) { heading() }
    ) {
        Text(
            if (placement == Placement.Backlog) "BACKLOG" else "THREADS",
            style = MaterialTheme.typography.labelMedium,
            letterSpacing = 1.4.sp,
            color = RiverPilotPalette.muted,
        )
        Spacer(Modifier.height(6.dp))
        Text(
            if (total == 1) "1 thread" else "$total threads",
            style = MaterialTheme.typography.headlineLarge,
            color = RiverPilotPalette.ink,
        )
        if (parts.isNotEmpty()) {
            Spacer(Modifier.height(12.dp))
            BoxWithConstraints(Modifier.fillMaxWidth()) {
                val gap = minOf(3.dp, maxWidth / (2 * parts.size))
                val track = maxWidth - gap * (parts.size - 1)
                val minimum = minOf(4.dp, track / parts.size)
                Row(
                    Modifier.fillMaxWidth().height(6.dp),
                    horizontalArrangement = Arrangement.spacedBy(gap),
                ) {
                    var remainingWidth = track
                    var remainingCount = total
                    for ((index, part) in parts.withIndex()) {
                        val (state, count) = part
                        // Reserve a visible segment for each state, even if one accounts for almost
                        // every thread.
                        val available = remainingWidth - minimum * (parts.lastIndex - index)
                        val width =
                            (remainingWidth * (count.toFloat() / remainingCount)).coerceIn(
                                minimum,
                                maxOf(minimum, available),
                            )
                        Spacer(
                            Modifier.width(width)
                                .fillMaxHeight()
                                .background(state.color, CircleShape)
                        )
                        remainingWidth -= width
                        remainingCount -= count
                    }
                }
            }
            Spacer(Modifier.height(10.dp))
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(14.dp),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                for ((state, count) in parts) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Spacer(
                            Modifier.size(7.dp).background(state.color, RoundedCornerShape(2.dp))
                        )
                        Text(
                            state.phrase(count),
                            style = MaterialTheme.typography.bodySmall,
                            color = RiverPilotPalette.muted,
                        )
                    }
                }
            }
        }
    }
}
