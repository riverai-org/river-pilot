package ai.river.pilot.lab

import ai.river.pilot.AppTab
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlacementConfirmation
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WarpSection
import ai.river.pilot.lab.fixtures.componentAlert
import ai.river.pilot.lab.fixtures.componentMarkdown
import ai.river.pilot.lab.fixtures.componentPR
import ai.river.pilot.lab.fixtures.componentReply
import ai.river.pilot.lab.fixtures.componentRow
import ai.river.pilot.ui.AlertCard
import ai.river.pilot.ui.ArrangeWarpsForm
import ai.river.pilot.ui.Caption
import ai.river.pilot.ui.ChiefButton
import ai.river.pilot.ui.EarlierHistory
import ai.river.pilot.ui.FieldStyle
import ai.river.pilot.ui.FloatingDock
import ai.river.pilot.ui.HistoryMenu
import ai.river.pilot.ui.HostActionButton
import ai.river.pilot.ui.HostActionStyle
import ai.river.pilot.ui.MarkdownView
import ai.river.pilot.ui.PilotMenu
import ai.river.pilot.ui.PlacementConfirmDialog
import ai.river.pilot.ui.RecordedReply
import ai.river.pilot.ui.RequestPill
import ai.river.pilot.ui.RiverPilotMetrics
import ai.river.pilot.ui.RiverPilotPalette
import ai.river.pilot.ui.RiverPilotTextField
import ai.river.pilot.ui.SyncBannerState
import ai.river.pilot.ui.ThreadBadges
import ai.river.pilot.ui.ThreadHistory
import ai.river.pilot.ui.ThreadListSyncBanner
import ai.river.pilot.ui.ThreadRowView
import ai.river.pilot.ui.Unavailable
import ai.river.pilot.ui.rememberDismissKeyboardOnScroll
import ai.river.pilot.ui.threadPRBadge
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp

internal fun componentsReady(id: String): String =
    when (id) {
        "thread-row" -> "thread-lab-row"
        "component-palette" -> "swatch-0"
        "component-type" -> "type-0"
        "component-icons" -> "status-Waiting"
        "component-warps" -> "warp-color-0"
        "component-dock" -> "floating-navigation"
        "component-controls" -> "component-search"
        "component-cards" -> "alert-lab-alert"
        "component-overlays" -> "placement-confirm-accept"
        "component-composer" -> "composer-model"
        "component-attachments" -> "attachments"
        "component-markdown" -> "component-code-table"
        "component-feedback" -> "sync-banner-retry"
        else -> error("Unknown component: $id")
    }

@Composable
internal fun ComponentsScene(id: String) {
    Column(
        Modifier.fillMaxSize()
            .nestedScroll(rememberDismissKeyboardOnScroll())
            .verticalScroll(rememberScrollState())
            .padding(RiverPilotMetrics.pageMargin),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        when (id) {
            "thread-row" -> ThreadRowSample()
            "component-palette" -> PaletteSamples()
            "component-type" -> TypeSamples()
            "component-icons" -> IconSamples()
            "component-warps" -> WarpSamples()
            "component-dock" -> DockSample()
            "component-controls" -> ControlSamples()
            "component-cards" -> CardSamples()
            "component-overlays" -> OverlaySamples()
            "component-composer" -> ComposerSamples()
            "component-attachments" -> AttachmentSamples()
            "component-markdown" ->
                MarkdownView(componentMarkdown, Modifier.testTag("component-code-table"))
            "component-feedback" -> FeedbackSamples()
            else -> error("Unknown component: $id")
        }
    }
}

@Composable
private fun ThreadRowSample() {
    val row = componentRow(LocalLongText.current)
    var unread by remember { mutableStateOf(row.thread.unread) }
    var selected by remember { mutableStateOf(false) }
    var online by remember { mutableStateOf(true) }
    Surface(shape = MaterialTheme.shapes.large, color = RiverPilotPalette.card) {
        ThreadRowView(
            row.copy(thread = row.thread.copy(unread = unread)),
            depth = 0,
            showHost = true,
            online = online,
            isSelected = selected,
            connectionLabel = if (online) null else "Offline",
            pullRequests = listOf(componentPR),
            waiting = 2,
            onOpen = { selected = !selected },
            onAction = { if (it is Action.SetUnread) unread = it.unread },
        )
    }
    Caption(
        if (online) "Tap to select. Hold for read actions."
        else "Tap to select. Read actions are unavailable offline."
    )
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        FilterChip(!online, { online = !online }, { Text("Offline") })
    }
}

@Composable
private fun DockSample() {
    val open = LocalOpenScene.current
    var selected by remember { mutableStateOf(AppTab.Threads) }
    var badges by remember { mutableStateOf(true) }
    FloatingDock(
        selected,
        if (badges) 4 else 0,
        { selected = it },
        { open("new") },
        unreadBriefs = if (badges) 2 else 0,
    )
    Caption("Selected: ${stringResource(selected.titleResource)}")
    FilterChip(badges, { badges = !badges }, { Text("Unread and waiting badges") })
    Row(
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        ChiefButton(badges) { open("chief") }
        RequestPill(4) { open("inbox") }
    }
    Caption("Pull request · ready, checking, blocked")
    FlowRow(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
        ThreadBadges(threadPRBadge(listOf(componentPR), true), 0, "1m")
        ThreadBadges(threadPRBadge(listOf(componentPR.copy(checks = "pending")), true), 1, "5m")
        ThreadBadges(threadPRBadge(listOf(componentPR.copy(checks = "failed")), true), 12, "1h")
    }
}

@Composable
private fun ControlSamples() {
    val focus = remember { FocusRequester() }
    var query by remember { mutableStateOf("") }
    var title by remember { mutableStateOf("Navigation review") }
    var pinned by remember { mutableStateOf(true) }
    var archived by remember { mutableStateOf(false) }
    var saved by remember { mutableStateOf<String?>(null) }
    RiverPilotTextField(
        query,
        { query = it },
        "Search threads",
        Modifier.fillMaxWidth().testTag("component-search"),
        fieldStyle = FieldStyle.Search,
    )
    RiverPilotTextField(
        title,
        { title = it },
        "Title",
        Modifier.fillMaxWidth().focusRequester(focus),
    )
    LaunchedEffect(focus) { focus.requestFocus() }
    RiverPilotTextField("Studio", {}, "Computer", Modifier.fillMaxWidth(), enabled = false)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        FilterChip(pinned, { pinned = !pinned }, { Text("Pinned") })
        FilterChip(archived, { archived = !archived }, { Text("Archived") })
        FilterChip(false, {}, { Text("Shared") }, enabled = false)
    }
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        HostActionButton(
            "Save",
            "Saving…",
            "component-save",
            title.isNotBlank(),
            style = HostActionStyle.Filled,
        ) {
            saved = title
            true
        }
        HostActionButton(
            "Clear",
            "Clearing…",
            "component-clear",
            true,
            style = HostActionStyle.Outlined,
        ) {
            title = ""
            query = ""
            saved = null
            true
        }
        HostActionButton("Publish", "Publishing…", "component-publish", false) { false }
    }
    saved?.let { Caption("Saved locally: $it") }
}

@Composable
private fun CardSamples() {
    val open = LocalOpenScene.current
    var dismissed by remember { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    val history = remember {
        ThreadHistory().apply {
            earlier = EarlierHistory.Available
            loadEarlier = { earlier = EarlierHistory.None }
        }
    }
    if (dismissed) TextButton(onClick = { dismissed = false }) { Text("Restore alert") }
    else
        AlertCard(componentAlert, enabled = true) {
            dismissed = true
            true
        }
    Box {
        OutlinedButton(onClick = { menu = true }, modifier = Modifier.testTag("component-menu")) {
            Text("Conversation menu")
        }
        PilotMenu(menu, { menu = false }) {
            HistoryMenu(history, supportsDocs = true) { menu = false }
        }
    }
    LaunchedEffect(history.documents) {
        if (history.documents) {
            history.documents = false
            open("docs")
        }
    }
    if (history.earlier == EarlierHistory.None) {
        MarkdownView(
            "**Previous decision**\n\nUse the same navigation labels on phones and tablets.",
            Modifier.testTag("component-earlier"),
        )
    }
    RecordedReply("lab-answer", componentReply)
    Caption("Offline")
    AlertCard(componentAlert.copy(id = "offline"), enabled = false) { false }
}

@Composable
private fun OverlaySamples() {
    val row = componentRow(LocalLongText.current)
    var dialog by remember { mutableStateOf(true) }
    var sheet by remember { mutableStateOf(false) }
    var retired by remember { mutableStateOf(false) }
    var warp by remember { mutableStateOf("Mobile") }
    Text(row.thread.title, style = MaterialTheme.typography.titleMedium)
    Caption("$warp · ${if (retired) "Retired" else "Active"}")
    OutlinedButton(onClick = { if (retired) retired = false else dialog = true }) {
        Text(if (retired) "Restore thread" else "Retire thread…")
    }
    OutlinedButton(onClick = { sheet = true }) { Text("Rename warp…") }
    if (dialog) {
        PlacementConfirmDialog(
            PlacementConfirmation(
                row.thread,
                Placement.Retired,
                emptyList(),
                familyKeys = setOf(row.key),
            ),
            onDismiss = { dialog = false },
            onConfirm = { retired = true },
        )
    }
    if (sheet) {
        ArrangeWarpsForm(
            placement = Placement.Active,
            sections =
                listOf(
                    WarpSection(
                        "mobile",
                        row.hostId,
                        "mobile",
                        Placement.Active,
                        warp,
                        0,
                        listOf(row),
                    )
                ),
            online = true,
            canReorder = false,
            renameWarpId = "mobile",
            act = { action ->
                if (action is Action.UpdateWarp) warp = action.name
                action is Action.UpdateWarp
            },
            refresh = {},
            onClose = { sheet = false },
        )
    }
}

@Composable
private fun FeedbackSamples() {
    var recovered by remember { mutableStateOf(false) }
    if (recovered) {
        val row = componentRow(LocalLongText.current)
        val open = LocalOpenScene.current
        var unread by remember { mutableStateOf(false) }
        ThreadRowView(
            row.copy(
                attention = Attention.Idle,
                thread = row.thread.copy(status = ThreadStatus.Idle, unread = unread),
                activity = "Synced",
            ),
            depth = 0,
            showHost = true,
            online = true,
            onOpen = { open("chat") },
            onAction = { if (it is Action.SetUnread) unread = it.unread },
        )
        TextButton(onClick = { recovered = false }) { Text("Simulate sync failure") }
    } else {
        ThreadListSyncBanner(SyncBannerState.SyncError("studio", "Studio")) { recovered = true }
    }
    ThreadListSyncBanner(SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, null, 2))
    Unavailable("No threads", description = "Start a conversation to see it here.") {
        val open = LocalOpenScene.current
        TextButton(onClick = { open("new") }) { Text("New thread") }
    }
}
