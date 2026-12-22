package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.ThreadAlertChoice
import ai.river.pilot.ThreadAlerts
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadKey
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal enum class ThreadMenuPage {
    Actions,
    Notifications,
}

internal class ThreadNotificationOptions(
    val choice: ThreadAlertChoice,
    val enabled: Boolean,
    val choose: (ThreadAlertChoice) -> Unit,
)

internal fun ThreadAlerts.options(key: ThreadKey) =
    choice(key)?.let {
        ThreadNotificationOptions(it, enabled) { selected -> choose(key, selected) }
    }

/**
 * Resolve the paired computer's preference only while its menu is open, never for every list row.
 */
@Composable
internal fun ThreadPopup(
    page: ThreadMenuPage?,
    notifications: (() -> ThreadNotificationOptions?)?,
    navigate: (ThreadMenuPage?) -> Unit,
    button: @Composable () -> Unit,
    source: MenuButton = MenuButton.Icon,
    actions: @Composable (ThreadAlertChoice?) -> Unit,
) {
    val closing = remember {
        mutableStateOf<Pair<ThreadMenuPage, ThreadNotificationOptions?>?>(null)
    }
    val options = if (page == null) closing.value?.second else notifications?.invoke()
    if (page != null) SideEffect { closing.value = page to options }
    val choosing = (page ?: closing.value?.first) == ThreadMenuPage.Notifications && options != null
    PilotMenu(
        page != null,
        { navigate(null) },
        width = if (choosing) 288.dp else 266.dp,
        page = choosing,
        button = button,
        source = source,
    ) {
        ThreadMenuBody(
            choosing = choosing,
            options = options,
            navigate = navigate,
            onDismissAction = { action ->
                navigate(null)
                action()
            },
            actions = actions,
        )
    }
}

@Composable
internal fun ThreadMenuBody(
    choosing: Boolean,
    options: ThreadNotificationOptions?,
    navigate: (ThreadMenuPage?) -> Unit,
    onDismissAction: (() -> Unit) -> Unit,
    actions: @Composable (ThreadAlertChoice?) -> Unit,
) {
    if (choosing && options != null) {
        PilotMenuItem(
            ThreadGlyph.Back,
            stringResource(R.string.thread_notifications),
            modifier = Modifier.testTag("thread-alert-back"),
            heading = true,
        ) {
            navigate(ThreadMenuPage.Actions)
        }
        PilotMenuDivider()
        if (!options.enabled)
            Text(
                stringResource(R.string.thread_alerts_off),
                modifier = Modifier.padding(horizontal = 20.dp, vertical = 6.dp),
                style = MaterialTheme.typography.bodySmall,
                color = RiverPilotPalette.muted,
            )
        Column(Modifier.selectableGroup()) {
            for (choice in ThreadAlertChoice.entries) {
                PilotMenuItem(
                    when (choice) {
                        ThreadAlertChoice.Default -> ThreadGlyph.Bell
                        ThreadAlertChoice.Always -> ThreadGlyph.Ring
                        ThreadAlertChoice.Mute -> ThreadGlyph.Mute
                    },
                    choice.label(),
                    modifier = Modifier.testTag("thread-alert-$choice"),
                    selected = options.choice == choice,
                    detail =
                        when (choice) {
                            ThreadAlertChoice.Default ->
                                stringResource(R.string.thread_alerts_follow)
                            ThreadAlertChoice.Always -> stringResource(R.string.thread_alerts_turns)
                            ThreadAlertChoice.Mute -> null
                        },
                ) {
                    onDismissAction { options.choose(choice) }
                }
            }
        }
    } else actions(options?.choice)
}

@Composable
private fun ThreadAlertChoice.label() =
    stringResource(
        when (this) {
            ThreadAlertChoice.Default -> R.string.thread_alerts_default
            ThreadAlertChoice.Always -> R.string.thread_alerts_always
            ThreadAlertChoice.Mute -> R.string.thread_alerts_mute
        }
    )

@Composable
internal fun PilotMenuDivider() {
    HorizontalDivider(
        Modifier.padding(horizontal = 18.dp, vertical = 4.dp),
        color = RiverPilotPalette.border,
    )
}

@Composable
internal fun ThreadNotificationMenuItem(
    choice: ThreadAlertChoice,
    tag: String,
    onClick: () -> Unit,
) {
    PilotMenuItem(
        ThreadGlyph.Bell,
        stringResource(R.string.thread_notifications),
        modifier = Modifier.testTag(tag),
        current = choice.label(),
        onClick = onClick,
    )
}

@Composable
internal fun PilotMenuItem(
    glyph: ThreadGlyph?,
    label: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    destructive: Boolean = false,
    current: String? = null,
    selected: Boolean? = null,
    checked: Boolean? = null,
    dot: Color? = null,
    maxLines: Int = Int.MAX_VALUE,
    detail: String? = null,
    heading: Boolean = false,
    onClick: () -> Unit,
) {
    val color =
        when {
            !enabled -> RiverPilotPalette.subtle
            destructive -> RiverPilotPalette.error
            else -> RiverPilotPalette.ink
        }
    Row(
        modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp)
            .clip(RoundedCornerShape(12.dp))
            .then(
                if (selected == true) Modifier.background(RiverPilotPalette.colors.control)
                else Modifier
            )
            .then(
                if (checked != null)
                    Modifier.toggleable(checked, enabled = enabled, role = Role.Checkbox) {
                        onClick()
                    }
                else if (selected != null)
                    Modifier.selectable(
                        selected,
                        enabled = enabled,
                        role = Role.RadioButton,
                        onClick = onClick,
                    )
                else
                    Modifier.clickable(
                        enabled = enabled,
                        role = Role.Button,
                        onClickLabel =
                            if (heading) stringResource(R.string.thread_actions_back) else null,
                        onClick = onClick,
                    )
            )
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .padding(horizontal = 12.dp, vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (glyph != null) Icon(glyph.image, null, Modifier.size(20.dp), tint = color)
        if (dot != null) Spacer(Modifier.size(8.dp).background(dot, CircleShape))
        FlowRow(
            Modifier.weight(1f),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                label,
                color = color,
                maxLines = maxLines,
                overflow = TextOverflow.Ellipsis,
                style =
                    if (heading) MaterialTheme.typography.titleMedium
                    else MaterialTheme.typography.bodyMedium,
                fontWeight =
                    if (heading || selected == true) FontWeight.Medium else FontWeight.Normal,
            )
            if (detail != null)
                Text(
                    detail,
                    Modifier.fillMaxWidth(),
                    color = RiverPilotPalette.muted,
                    style = MaterialTheme.typography.bodySmall,
                )
            if (current != null)
                Text(
                    current,
                    color = RiverPilotPalette.muted,
                    style = MaterialTheme.typography.bodySmall,
                )
        }
        if (current != null) {
            Icon(ThreadGlyph.Next.image, null, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
        }
        if (selected == true || checked == true)
            Icon(ThreadGlyph.Check.image, null, Modifier.size(20.dp), tint = color)
    }
}

internal val Placement.menuGlyph: ThreadGlyph
    get() =
        when (this) {
            Placement.Active -> ThreadGlyph.Active
            Placement.Backlog -> ThreadGlyph.Backlog
            Placement.Retired -> ThreadGlyph.Retire
        }

/** Outline glyphs share a 24-unit grid. Only navigation arrows mirror in RTL. */
internal enum class ThreadGlyph(private val path: String, private val mirror: Boolean = false) {
    Peek("M2 12Q12 -3 22 12Q12 27 2 12Z M15 12a3 3 0 1 1 -6 0a3 3 0 1 1 6 0"),
    Star("M12 2.6l2.9 5.9 6.5.9-4.7 4.6 1.1 6.5L12 17.4 6.2 20.5l1.1-6.5-4.7-4.6 6.5-.9Z"),
    StarOff(
        "M2 2l20 20 M10.4 5.9L12 2.6l2.9 5.9 6.5.9-3.3 3.2 M15.6 19.3L12 17.4 6.2 20.5l1.1-6.5-4.7-4.6 3.4-.5"
    ),
    Read("M22 12a10 10 0 1 1 -20 0a10 10 0 1 1 20 0 M7.5 12l3 3 6-6"),
    Unread("M21 12a9 9 0 1 1 -9-9 M21 5a2 2 0 1 1 -4 0a2 2 0 1 1 4 0"),
    Bell("M10 20q2 3 4 0M6 10a6 6 0 0 1 12 0q0 4 2 6v1H4v-1q2-2 2-6M12 2v2"),
    Ring("M10 20q2 3 4 0M6 10a6 6 0 0 1 12 0q0 4 2 6v1H4v-1q2-2 2-6M3 8Q3 4 6 2M21 8Q21 4 18 2"),
    Mute("M2 2l20 20 M6 6q-1 2-1 6l-2 5h14M10 4q8-2 8 7l1 2M10 20q2 3 4 0"),
    Rename("M4 16L16 4q2-2 4 0t0 4L8 20l-5 1zM14 6l4 4"),
    Backlog("M4 13V5h16v8M2 13h6l2 3h4l2-3h6v7H2zM12 2v9M9 8l3 3 3-3"),
    Active("M2 13h6l2 3h4l2-3h6v7H2zM12 11V2M8 6l4-4 4 4"),
    Retire("M3 3h18v5H3zM5 8v12h14V8M10 12h4"),
    Stop("M5 5h14v14H5z"),
    Next("M9 5l7 7-7 7", true),
    Back("M15 5l-7 7 7 7", true),
    Check("M4 12l5 5L20 6"),
    Add("M12 5v14M5 12h14"),
    Arrange("M7 15l5 5 5-5M7 9l5-5 5 5"),
    Inbox("M3 13l4-9h10l4 9v7H3zM3 13h5l2 3h4l2-3h5"),
    Count("M4 10h16M4 15h16M10 4L7 21M17 4l-3 17"),
    Resume("M6 4l13 8-13 8z", true),
    Undo("M9 5l-6 6 6 6M3 11h11q7 0 7 8", true),
    History("M3 11a9 9 0 1 1 2 7M3 5v6h6M12 7v5l3 2"),
    Clock("M21 12a9 9 0 1 1 -18 0a9 9 0 1 1 18 0 M12 7v5l3 2"),
    Docs("M5 3h9l5 5v13H5zM14 3v5h5M9 12h6M9 16h4"),
    Settings(
        "M3 6h4m4 0h10M3 18h10m4 0h4M11 6a2 2 0 1 1 -4 0a2 2 0 1 1 4 0M17 18a2 2 0 1 1 -4 0a2 2 0 1 1 4 0"
    ),
    Model("M12 2l9 5v10l-9 5-9-5V7zM3 7l9 5 9-5M12 12v10"),
    PullRequest(
        "M5 7v10M19 17v-7q0-5-5-5h-3m3-3-3 3 3 3M7 5a2 2 0 1 1 -4 0a2 2 0 1 1 4 0M7 19a2 2 0 1 1 -4 0a2 2 0 1 1 4 0M21 19a2 2 0 1 1 -4 0a2 2 0 1 1 4 0"
    ),
    Thread("M3 4h18v13H9l-6 4z"),
    Copy("M8 8h13v13H8zM4 16H3V3h13v1"),
    Up("M12 20V4M5 11l7-7 7 7"),
    Down("M12 4v16M5 13l7 7 7-7"),
    Photo("M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2zM3 17l5-5 4 4 4-5 5 6M11 8a1.5 1.5 0 1 1-3 0a1.5 1.5 0 1 1 3 0"),
    Folder("M3 6q0-2 2-2h5l2 3h7q2 0 2 2v9q0 2-2 2H5q-2 0-2-2zM3 10h18"),
    Layers("M12 3l10 5-10 5L2 8zM2 12l10 5 10-5M2 16l10 5 10-5"),
    Browser("M22 12a10 10 0 1 1-20 0a10 10 0 1 1 20 0M17 7l-3 7-7 3 3-7z"),
    Link("M10 13a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-2 2M14 11a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l2-2"),
    Computer("M4 4h16v13H4zM2 20h20");

    val image by lazy {
        ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f, autoMirror = mirror)
            .addPath(
                addPathNodes(path),
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 1.8f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            )
            .build()
    }
}
