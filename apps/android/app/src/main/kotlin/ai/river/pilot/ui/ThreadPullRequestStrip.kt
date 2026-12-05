package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.PullRequestBadge
import ai.river.pilot.kit.badges
import ai.river.pilot.kit.stage
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp

@Composable
internal fun ThreadPullRequestStrip(pr: DashboardPR, open: (() -> Unit)?) {
    val number = pr.number?.let { stringResource(R.string.conversation_pr_number, it) }
    val pullRequest = stringResource(R.string.conversation_pr_title)
    val badges = pr.badges
    val description =
        (listOfNotNull(
                listOfNotNull(pullRequest, number).joinToString(" "),
                pr.title.takeIf { it.isNotBlank() },
            ) + badges.map { it.label })
            .joinToString(", ")
    val action =
        if (open == null) Modifier
        else
            Modifier.clickable(
                role = Role.Button,
                onClickLabel = stringResource(R.string.conversation_open_pr),
                onClick = open,
            )
    Box(
        Modifier.fillMaxWidth()
            .padding(horizontal = 16.dp)
            .clip(CircleShape)
            .then(action)
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .semantics { contentDescription = description }
            .testTag("thread-pr"),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            Modifier.fillMaxWidth()
                .heightIn(min = 38.dp)
                .border(1.dp, RiverPilotPalette.border, CircleShape)
                .padding(horizontal = 12.dp, vertical = 2.dp)
                .clearAndSetSemantics {},
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painterResource(R.drawable.ic_pull_request),
                null,
                Modifier.size(16.dp),
                tint = pr.stage.tint,
            )
            Text(
                number ?: pullRequest,
                style = MaterialTheme.typography.titleSmall,
                color = RiverPilotPalette.primaryText,
            )
            FittingBadges(badges, Modifier.weight(1f))
            if (open != null)
                Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    null,
                    Modifier.size(16.dp),
                    tint = RiverPilotPalette.subtle,
                )
        }
    }
}

/** Show whole pills in status order. The strip's accessible label includes every status. */
@Composable
private fun FittingBadges(badges: List<PullRequestBadge>, modifier: Modifier) {
    Layout(modifier = modifier, content = { for (badge in badges) BadgePill(badge) }) {
        children,
        constraints ->
        val spacing = 6.dp.roundToPx()
        val pills = children.map { it.measure(Constraints(maxHeight = constraints.maxHeight)) }
        var used = 0
        val shown =
            pills.takeWhile { pill ->
                used += pill.width + if (used == 0) 0 else spacing
                used <= constraints.maxWidth
            }
        val height = shown.maxOfOrNull { it.height } ?: 0
        layout(constraints.maxWidth, height) {
            var x = 0
            for (pill in shown) {
                pill.placeRelative(x, (height - pill.height) / 2)
                x += pill.width + spacing
            }
        }
    }
}
