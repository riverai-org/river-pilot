package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.PullRequestBadge
import ai.river.pilot.kit.PullRequestStage
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.badges
import ai.river.pilot.kit.stage
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import ai.river.pilot.kit.githubPullRequest
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.net.URI

internal val PullRequestStage.tint: Color @Composable get() = when (this) {
    PullRequestStage.Ready -> RiverPilotPalette.success
    PullRequestStage.Blocked -> RiverPilotPalette.error
    PullRequestStage.InFlight -> RiverPilotPalette.muted
}

private val PullRequestStage.barColor: Color @Composable get() = if (this == PullRequestStage.InFlight) RiverPilotPalette.ink else tint

@Composable
internal fun SmallLabel(text: String, modifier: Modifier = Modifier) {
    Text(text.uppercase(), modifier, style = MaterialTheme.typography.labelMedium, letterSpacing = 1.3.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
internal fun PullRequestSummary(counts: Map<PullRequestStage, Int>) {
    val ready = counts[PullRequestStage.Ready] ?: 0
    val parts = PullRequestStage.entries.mapNotNull { stage -> counts[stage]?.takeIf { it > 0 }?.let { stage to it } }
    Column(Modifier.fillMaxWidth().padding(bottom = 22.dp)) {
        Text(when {
            ready == 0 -> "Nothing to merge"
            else -> "$ready ready to merge"
        }, Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
        Row(Modifier.fillMaxWidth().padding(top = 12.dp, bottom = 10.dp).height(6.dp), horizontalArrangement = Arrangement.spacedBy(3.dp)) {
            for ((stage, n) in parts) Spacer(Modifier.weight(n.toFloat()).fillMaxHeight().background(stage.barColor, CircleShape))
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(14.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            for ((stage, n) in parts) Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                Spacer(Modifier.size(7.dp).background(stage.barColor, RoundedCornerShape(2.dp)))
                val label = if (stage == PullRequestStage.Ready) "ready" else stage.title.lowercase()
                Text("$n $label", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
internal fun DashboardSectionLabel(title: String, detail: String?) {
    FlowRow(
        Modifier.fillMaxWidth().padding(start = 2.dp, end = 2.dp, bottom = 8.dp),
        horizontalArrangement = Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically,
    ) {
        SmallLabel(title, Modifier.padding(end = 8.dp).semantics { heading() })
        if (detail != null) Text(detail, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

internal class DashboardActions(
    val openThread: (ThreadKey) -> Unit,
    val openPR: (HostedPR) -> Unit,
    val copyLink: (String) -> Unit,
)

@Composable
internal fun dashboardActions(model: AppModel, groups: Map<PullRequestStage, List<HostedPR>> = emptyMap()): DashboardActions {
    val context = androidx.compose.ui.platform.LocalContext.current
    return remember(model, context, groups) {
        DashboardActions(model::open, { row ->
            val pages = PullRequestStage.entries.flatMap { groups[it].orEmpty() }
                .filter { githubPullRequest(it.pr.url, it.pr.number) }
            model.openPR(row, pages)
        }) { link ->
            context.getSystemService(android.content.ClipboardManager::class.java)
                .setPrimaryClip(android.content.ClipData.newPlainText("Pull request", link))
        }
    }
}

@Composable
internal fun PullRequestRow(model: AppModel, row: HostedPR) = PullRequestRow(dashboardActions(model), row)

@Composable
internal fun PullRequestRow(actions: DashboardActions, row: HostedPR, card: Boolean = false, first: Boolean = true, last: Boolean = true) {
    val pr = row.pr
    val colors = MaterialTheme.colorScheme
    val parsedUrl = remember(pr.url) { runCatching { URI(pr.url) }.getOrNull() }
    val copyableUrl = parsedUrl?.let { (it.scheme == "https" || it.scheme == "http") && !it.host.isNullOrBlank() } == true
    var menu by remember(row.id) { mutableStateOf(false) }
    val top = if (first && card) 20.dp else 0.dp
    val bottom = if (last && card) 20.dp else 0.dp
    val shape = RoundedCornerShape(topStart = top, topEnd = top, bottomStart = bottom, bottomEnd = bottom)
    val fill = if (card) RiverPilotPalette.card else Color.Transparent
    Box {
        Column(Modifier.fillMaxWidth().clip(shape).background(fill).combinedClickable(
            role = Role.Button, onLongClickLabel = "More actions", onLongClick = { menu = true },
            onClick = { if (githubPullRequest(pr.url, pr.number)) actions.openPR(row) else actions.openThread(row.threadKey) },
        ).testTag("pr-${pr.id}")) {
            if (!first) HorizontalDivider(Modifier.padding(start = if (card) 40.dp else 26.dp), color = colors.outlineVariant)
            Row(Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget).padding(horizontal = if (card) 14.dp else 2.dp, vertical = 12.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Icon(painterResource(R.drawable.ic_pull_request), null, Modifier.padding(top = 3.dp).size(16.dp), tint = pr.stage.tint)
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Text(pr.title.ifBlank { "Pull request" }, style = MaterialTheme.typography.bodyLarge, color = colors.onSurface, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(listOfNotNull(pr.number?.let { "#$it" }, pr.threadTitle.ifBlank { "Untitled" }).joinToString(" · "), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    val badges = pr.badges
                    if (badges.isNotEmpty()) FlowRow(Modifier.padding(top = 4.dp), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
                        for (badge in badges) BadgePill(badge)
                    }
                }
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.padding(top = 2.dp).size(18.dp), tint = colors.onSurfaceVariant)
            }
        }
        PilotMenu(menu, { menu = false }) {
            PilotMenuItem(ThreadGlyph.Thread, "Open thread") { menu = false; actions.openThread(row.threadKey) }
            if (copyableUrl) PilotMenuItem(ThreadGlyph.Copy, "Copy link") {
                menu = false
                actions.copyLink(pr.url)
            }
        }
    }
}

@Composable
internal fun BadgePill(badge: PullRequestBadge) {
    val ink = when (badge.tone) {
        PullRequestBadge.Tone.Good -> RiverPilotPalette.success
        PullRequestBadge.Tone.Bad -> RiverPilotPalette.error
        PullRequestBadge.Tone.Running, PullRequestBadge.Tone.Plain -> RiverPilotPalette.muted
    }
    val fill = when (badge.tone) {
        PullRequestBadge.Tone.Good -> ink.copy(alpha = 0.13f)
        PullRequestBadge.Tone.Bad -> ink.copy(alpha = 0.11f)
        PullRequestBadge.Tone.Running, PullRequestBadge.Tone.Plain -> RiverPilotPalette.inset
    }
    Row(Modifier.background(fill, CircleShape).heightIn(min = 23.dp).padding(horizontal = 9.dp), horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
        when (badge.tone) {
            PullRequestBadge.Tone.Good -> Icon(Icons.Filled.Check, null, Modifier.size(13.dp), tint = ink)
            PullRequestBadge.Tone.Bad -> Icon(Icons.Filled.Close, null, Modifier.size(13.dp), tint = ink)
            PullRequestBadge.Tone.Running -> StateMark(ThreadMark.Running, Modifier, dimension = 12.sp, color = ink)
            PullRequestBadge.Tone.Plain -> Unit
        }
        Text(badge.label, style = MaterialTheme.typography.labelMedium, color = ink)
    }
}
