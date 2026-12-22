package ai.river.pilot.ui

import ai.river.pilot.R
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal enum class ReaderKind(val tag: String, val previous: Int, val next: Int) {
    Brief("brief", R.string.brief_previous, R.string.brief_next),
    PullRequest("pr", R.string.pr_previous, R.string.pr_next),
}

@Composable
internal fun ReaderHeading(title: String, paged: Boolean, compact: Boolean = false) {
    val style = MaterialTheme.typography.titleMedium
    val lines = if (compact) 1 else 3
    // Reserve the same title space on every page so a wrapped title cannot shift the pager.
    val minimum =
        if (paged) with(LocalDensity.current) { style.lineHeight.toDp() * lines } else 0.dp
    Box(Modifier.fillMaxWidth().heightIn(min = minimum), contentAlignment = Alignment.CenterStart) {
        Text(
            title,
            Modifier.semantics { heading() },
            style = style,
            maxLines = lines,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
internal fun ReaderSource(index: Int, count: Int, content: @Composable () -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = RiverPilotMetrics.pageMargin),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(
            Modifier.weight(1f).heightIn(min = RiverPilotMetrics.touchTarget),
            contentAlignment = Alignment.CenterStart,
        ) {
            content()
        }
        if (count > 1 && index >= 0) {
            val colors = FilterChipDefaults.filterChipColors()
            val style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum")
            val widest = stringResource(R.string.reader_position, count, count)
            val width = rememberTextMeasurer().measure(widest, style).size.width
            Box(
                Modifier.heightIn(min = RiverPilotMetrics.touchTarget),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    stringResource(R.string.reader_position, index + 1, count),
                    modifier =
                        Modifier.background(colors.selectedContainerColor, CircleShape)
                            .padding(horizontal = 12.dp, vertical = 4.dp)
                            .widthIn(min = with(LocalDensity.current) { width.toDp() }),
                    style = style,
                    textAlign = TextAlign.Center,
                    color = colors.selectedLabelColor,
                )
            }
        }
    }
}

@Composable
internal fun ReaderNavigation(kind: ReaderKind, index: Int, count: Int, onPage: (Int) -> Unit) {
    val disabled = RiverPilotPalette.ink.copy(alpha = 0.38f)
    HeaderButton(
        "${kind.tag}-previous",
        HeaderSlot.Start,
        { onPage(index - 1) },
        enabled = index > 0,
    ) {
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowLeft,
            stringResource(kind.previous),
            tint = if (index > 0) RiverPilotPalette.ink else disabled,
        )
    }
    HeaderButton(
        "${kind.tag}-next",
        HeaderSlot.End,
        { onPage(index + 1) },
        enabled = index < count - 1,
    ) {
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowRight,
            stringResource(kind.next),
            tint = if (index < count - 1) RiverPilotPalette.ink else disabled,
        )
    }
}
