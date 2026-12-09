package ai.river.pilot.ui

import ai.river.pilot.AppTab
import ai.river.pilot.R
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp

private val bottomGap = 8.dp
private val pillInset = 4.dp
private val dockHeight = RiverPilotMetrics.touchTarget + pillInset * 2
internal val floatingDockClearance = bottomGap + dockHeight + 8.dp

@Composable
internal fun FloatingDock(tab: AppTab, waitingCount: Int, onTab: (AppTab) -> Unit, onNewMessage: () -> Unit, modifier: Modifier = Modifier) {
    val colors = MaterialTheme.colorScheme
    val outline = BorderStroke(0.5.dp, colors.outlineVariant)
    Row(
        modifier.padding(horizontal = 12.dp).padding(bottom = bottomGap).widthIn(max = 284.dp).fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Surface(
            modifier = Modifier.weight(1f).testTag("floating-navigation"),
            shape = CircleShape, color = colors.surface, border = outline, shadowElevation = 1.dp,
        ) {
            Row(Modifier.selectableGroup().padding(pillInset)) {
                for (entry in AppTab.entries) {
                    val selected = entry == tab
                    val waiting = entry == AppTab.Threads && waitingCount > 0
                    val waitingLabel = if (waiting) pluralStringResource(R.plurals.threads_waiting, waitingCount, waitingCount) else null
                    Box(
                        Modifier.weight(1f).height(RiverPilotMetrics.touchTarget).clip(CircleShape)
                            .background(if (selected) colors.secondaryContainer else Color.Transparent)
                            .selectable(selected, role = Role.Tab, onClick = { onTab(entry) })
                            .testTag("tab-${entry.name}").semantics { if (waitingLabel != null) stateDescription = waitingLabel },
                        contentAlignment = Alignment.Center,
                    ) {
                        BadgedBox(badge = {
                            if (waiting) Badge(Modifier.clearAndSetSemantics {}, containerColor = RiverPilotPalette.needsYou, contentColor = RiverPilotPalette.needsYouInk) {
                                Text(waitingCount.toString(), style = MaterialTheme.typography.labelSmall)
                            }
                        }) {
                            val tint = if (selected) colors.onSecondaryContainer else colors.onSurfaceVariant
                            when (entry) {
                                AppTab.Threads -> Icon(painterResource(R.drawable.ic_threads), stringResource(entry.titleResource), tint = tint)
                                AppTab.PullRequests -> Icon(painterResource(R.drawable.ic_pull_request), stringResource(entry.titleResource), tint = tint)
                                AppTab.Search -> Icon(Icons.Filled.Search, stringResource(entry.titleResource), tint = tint)
                            }
                        }
                    }
                }
            }
        }
        Surface(onClick = onNewMessage, modifier = Modifier.size(dockHeight).testTag("new-message"), shape = CircleShape,
            color = colors.surface, contentColor = colors.onSurface, border = outline, shadowElevation = 1.dp) {
            Box(contentAlignment = Alignment.Center) { Icon(painterResource(R.drawable.ic_new_message), stringResource(R.string.dock_new_message), Modifier.size(24.dp)) }
        }
    }
}
