package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.badges
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal fun activePlan(thread: String, plans: List<PlanSummary>): PlanSummary? =
    plans
        .asSequence()
        .filter {
            it.threadId == thread &&
                it.id.isNotBlank() &&
                it.state != "completed" &&
                it.state != "done" &&
                it.tasks?.let { tasks -> tasks.total > 0 && tasks.done in 0..tasks.total } == true
        }
        .maxByOrNull { it.at.orEmpty() }

@Composable
internal fun ThreadChips(
    plan: PlanSummary?,
    prs: List<DashboardPR>,
    openPlan: (String) -> Unit,
    openPr: (() -> Unit)?,
    live: Boolean,
) {
    if (plan == null && prs.isEmpty()) return
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val tasks = plan?.tasks
        if (tasks != null) {
            val description =
                pluralStringResource(
                    R.plurals.chat_plan_progress,
                    tasks.total,
                    plan.title,
                    tasks.done,
                    tasks.total,
                )
            Box(
                Modifier.widthIn(max = 128.dp)
                    .clip(CircleShape)
                    .clickable(
                        role = Role.Button,
                        onClickLabel = stringResource(R.string.chat_open_plan),
                    ) {
                        openPlan(plan.id)
                    }
                    .heightIn(min = 36.dp)
                    .semantics { contentDescription = description }
                    .testTag("thread-plan-chip"),
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    Modifier.height(28.dp)
                        .background(ConversationColors.panel, CircleShape)
                        .border(1.dp, RiverPilotPalette.border, CircleShape)
                        .padding(horizontal = 10.dp)
                        .clearAndSetSemantics {},
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        Icons.AutoMirrored.Filled.List,
                        null,
                        Modifier.size(14.dp),
                        tint = RiverPilotPalette.muted,
                    )
                    Text(
                        "${tasks.done}/${tasks.total}",
                        style =
                            MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
        ThreadPullRequestStrip(prs, live, openPr)
    }
}

@Composable
internal fun ThreadPullRequestStrip(prs: List<DashboardPR>, live: Boolean, open: (() -> Unit)?) {
    val badge = threadPRBadge(prs, live) ?: return
    val single = prs.singleOrNull()
    val label =
        when {
            single == null -> stringResource(R.string.conversation_pr_count, prs.size)
            single.number != null ->
                stringResource(R.string.conversation_pr_number, single.number!!)
            else -> stringResource(R.string.conversation_pr_title)
        }
    val description =
        if (single == null) "$label, ${badge.description}"
        else {
            val status =
                (listOfNotNull(label, single.title.takeIf { it.isNotBlank() }) +
                        single.badges.map { it.label })
                    .joinToString(", ")
            if (badge.stale) stringResource(R.string.thread_pr_stale, status) else status
        }
    val action =
        if (open == null) Modifier
        else
            Modifier.clickable(
                role = Role.Button,
                onClickLabel =
                    stringResource(
                        if (single == null) R.string.conversation_open_prs
                        else R.string.conversation_open_pr
                    ),
                onClick = open,
            )
    Box(
        Modifier.clip(CircleShape)
            .then(action)
            .heightIn(min = 36.dp)
            .semantics { contentDescription = description }
            .testTag("thread-pr"),
        contentAlignment = Alignment.Center,
    ) {
        Row(
            Modifier.height(28.dp)
                .background(ConversationColors.panel, CircleShape)
                .border(1.dp, RiverPilotPalette.border, CircleShape)
                .padding(horizontal = 10.dp)
                .clearAndSetSemantics {},
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painterResource(R.drawable.ic_pull_request),
                null,
                Modifier.size(14.dp),
                tint = RiverPilotPalette.muted,
            )
            Text(
                label,
                style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = RiverPilotPalette.primaryText,
            )
            Spacer(Modifier.size(7.dp).background(badge.tint, CircleShape).testTag("thread-pr-dot"))
        }
    }
}
