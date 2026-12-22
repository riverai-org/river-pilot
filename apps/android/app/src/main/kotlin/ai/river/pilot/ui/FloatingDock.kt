package ai.river.pilot.ui

import ai.river.pilot.AppTab
import ai.river.pilot.R
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

private val bottomGap = 8.dp
private val pillInset = 5.dp
private val tabWidth = 52.dp
private val tabHeight = 44.dp
private val dockHeight = tabHeight + pillInset * 2
internal val floatingDockClearance = bottomGap + dockHeight + 8.dp

@Composable
internal fun FloatingDock(tab: AppTab, waitingCount: Int, onTab: (AppTab) -> Unit, onNewMessage: () -> Unit, modifier: Modifier = Modifier, unreadBriefs: Int = 0) {
    val colors = MaterialTheme.colorScheme
    val outline = BorderStroke(0.5.dp, colors.outlineVariant)
    Row(
        modifier.padding(horizontal = 12.dp).padding(bottom = bottomGap),
        horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Surface(
            modifier = Modifier.testTag("floating-navigation"),
            shape = CircleShape, color = colors.surface, border = outline, shadowElevation = 1.dp,
        ) {
            Row(Modifier.selectableGroup().padding(pillInset), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                for (entry in AppTab.entries) {
                    val selected = entry == tab
                    val waiting = entry == AppTab.Threads && waitingCount > 0
                    val unread = entry == AppTab.Docs && unreadBriefs > 0
                    val badgeLabel = when {
                        waiting -> pluralStringResource(R.plurals.threads_waiting, waitingCount, waitingCount)
                        unread -> pluralStringResource(R.plurals.docs_unread_briefs, unreadBriefs, unreadBriefs)
                        else -> null
                    }
                    var focused by remember(entry) { mutableStateOf(false) }
                    Box(
                        Modifier.size(tabWidth, tabHeight).clip(CircleShape)
                            .onFocusChanged { focused = it.isFocused }
                            .then(if (focused) Modifier.border(2.dp, colors.primary, CircleShape) else Modifier)
                            .selectable(selected, interactionSource = null, indication = null, role = Role.Tab, onClick = { onTab(entry) })
                            .testTag("tab-${entry.name}").semantics { if (badgeLabel != null) stateDescription = badgeLabel },
                        contentAlignment = Alignment.Center,
                    ) {
                        key(entry) { DockSelection(entry, selected) }
                        if (unread) {
                            Spacer(
                                Modifier.align(Alignment.TopEnd)
                                    .offset(x = (-13).dp, y = 7.dp)
                                    .size(8.dp)
                                    .background(RiverPilotPalette.unread, CircleShape)
                                    .testTag("docs-unread"),
                            )
                        }
                        if (waiting) {
                            Box(
                                Modifier.align(Alignment.TopEnd)
                                    .offset(x = (-8).dp, y = 3.dp)
                                    .clearAndSetSemantics {}
                                    .defaultMinSize(minWidth = 18.dp, minHeight = 18.dp)
                                    .background(RiverPilotPalette.needsYou, CircleShape)
                                    .padding(horizontal = 5.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    waitingCount.toString(),
                                    style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                                    fontWeight = FontWeight.Bold,
                                    color = RiverPilotPalette.needsYouInk,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                }
            }
        }
        Surface(onClick = onNewMessage, modifier = Modifier.size(dockHeight).testTag("new-message"), shape = CircleShape,
            color = colors.surface, contentColor = colors.onSurface, border = outline, shadowElevation = 1.dp) {
            Box(contentAlignment = Alignment.Center) { Icon(Icons.Filled.Add, stringResource(R.string.dock_new_message), Modifier.size(22.dp)) }
        }
    }
}

@Composable
private fun DockSelection(tab: AppTab, selected: Boolean) {
    val colors = MaterialTheme.colorScheme
    val outline = when (tab) {
        AppTab.Threads -> painterResource(R.drawable.ic_threads)
        AppTab.Docs -> painterResource(R.drawable.ic_docs)
        AppTab.PullRequests -> painterResource(R.drawable.ic_dock_pull_request)
        AppTab.Search -> painterResource(R.drawable.ic_dock_search)
    }
    val emphasis = painterResource(
        when (tab) {
            AppTab.Threads -> R.drawable.ic_threads_filled
            AppTab.Docs -> R.drawable.ic_docs_filled
            AppTab.PullRequests -> R.drawable.ic_dock_pull_request_filled
            AppTab.Search -> R.drawable.ic_dock_search_filled
        },
    )
    val target = if (selected) 1f else 0f
    val motion = rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor != 0f
    val highlight by animateFloatAsState(target, tween(200, easing = LinearOutSlowInEasing), label = "Dock highlight")
    val weight = remember { Animatable(target) }
    val core = remember { Path() }
    LaunchedEffect(selected, motion) {
        if (weight.value == target) return@LaunchedEffect
        if (!motion) return@LaunchedEffect weight.snapTo(target)
        // Show the first ink on selection without waiting for the tween's first clock tick.
        if (selected && weight.value == 0f) weight.snapTo(0.2f)
        weight.animateTo(target, tween(72, delayMillis = if (selected) 0 else 30, easing = LinearEasing))
    }
    Canvas(Modifier.fillMaxSize(), contentDescription = stringResource(tab.titleResource)) {
        val progress = if (motion) highlight else target
        // Start as a disc behind the glyph, widening into the dock's pill as it settles.
        val height = size.height * progress
        val width = height + (size.width - size.height) * progress * progress
        drawRoundRect(
            colors.secondaryContainer, center - Offset(width / 2, height / 2), Size(width, height),
            cornerRadius = CornerRadius(height / 2), alpha = progress,
        )
        val tint = ColorFilter.tint(lerp(colors.onSurfaceVariant, colors.onSecondaryContainer, progress))
        val side = 21.dp.roundToPx().toFloat()
        val icon = Size(side, side)
        val fill = if (motion) weight.value else target
        translate(center.x - side / 2, center.y - side / 2) {
            // The fill travels inwards as the highlight expands. Only the document's
            // text reverses polarity; keep the other silhouettes drawn throughout.
            val page = tab == AppTab.Docs
            when (fill) {
                0f -> with(outline) { draw(icon, colorFilter = tint) }
                1f -> with(emphasis) { draw(icon, colorFilter = tint) }
                else -> {
                    core.rewind()
                    // Center each reveal on its own shape in the 24-unit Lucide viewport.
                    val unit = side / 24f
                    val remaining = unit * (1f - fill)
                    when (tab) {
                        AppTab.PullRequests -> {
                            core.addOval(Rect(Offset(6 * unit, 6 * unit), 2 * remaining))
                            core.addOval(Rect(Offset(18 * unit, 18 * unit), 2 * remaining))
                        }
                        AppTab.Search -> core.addOval(Rect(Offset(11 * unit, 11 * unit), 7 * remaining))
                        else -> core.addOval(Rect(Offset(side / 2, side / 2), 12 * remaining))
                    }
                    clipPath(core, ClipOp.Difference) { with(emphasis) { draw(icon, colorFilter = tint) } }
                    if (page) clipPath(core) { with(outline) { draw(icon, colorFilter = tint) } }
                }
            }
            if (!page && fill > 0f) with(outline) { draw(icon, colorFilter = tint) }
        }
    }
}
