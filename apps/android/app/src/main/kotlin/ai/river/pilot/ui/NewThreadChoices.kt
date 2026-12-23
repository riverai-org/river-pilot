package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.QueuedThread
import ai.river.pilot.kit.RemoteFolder
import ai.river.pilot.kit.cleanHostDisplayName
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal sealed interface NewMessagePanel {
    data object Computers : NewMessagePanel

    data class ChangeComputer(val target: String) : NewMessagePanel

    data object Warps : NewMessagePanel

    data object Recent : NewMessagePanel

    data class Browse(val folder: RemoteFolder, val firstIndex: Int = 0) : NewMessagePanel

    data object Models : NewMessagePanel
}

@Composable
private fun ComputerFolder(host: HostState, selected: String? = null, includeId: Boolean = false) {
    var recent by remember(host.id) { mutableStateOf<String?>(null) }
    LaunchedEffect(host.id, host.snapshot != null, selected) {
        if (selected == null)
            recent =
                withContext(Dispatchers.Default) {
                    host.snapshot
                        ?.threads
                        .orEmpty()
                        .asSequence()
                        .filter { it.cwd.isNotBlank() }
                        .maxByOrNull { it.lastUsedAt.orEmpty() }
                        ?.cwd
                }
    }
    val folder = selected ?: recent?.let { stringResource(R.string.destination_recent, it) }
    if (includeId && folder != null) Caption(host.id)
    Text(
        folder ?: host.id,
        modifier = if (recent != null) Modifier.testTag("computer-recent-${host.id}") else Modifier,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

internal enum class ComputerAvailability {
    Ready,
    Queued,
    Unavailable,
}

@Composable
internal fun DestinationPill(
    title: String,
    icon: ThreadGlyph,
    label: String,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    overflow: TextOverflow = TextOverflow.Ellipsis,
    trailing: @Composable () -> Unit,
) {
    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth(),
        shape = CircleShape,
        color = RiverPilotPalette.card,
        contentColor = if (enabled) RiverPilotPalette.ink else RiverPilotPalette.muted,
        border = BorderStroke(0.5.dp, RiverPilotPalette.colors.border),
    ) {
        Row(
            Modifier.heightIn(min = RiverPilotMetrics.touchTarget).padding(horizontal = 14.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(icon.image, label, Modifier.size(17.dp), tint = RiverPilotPalette.muted)
            Text(
                title,
                Modifier.weight(1f),
                style = MaterialTheme.typography.titleSmall,
                maxLines = 1,
                overflow = overflow,
            )
            trailing()
        }
    }
}

@Composable
internal fun ComputerChoice(
    hosts: List<HostState>,
    options: NewThreadOptions?,
    attempted: Boolean,
    enabled: Boolean,
    initialPanel: NewMessagePanel? = null,
    availability: (HostState) -> ComputerAvailability,
    onChoose: (String) -> Unit,
) {
    val id = options?.host
    var expanded by remember { mutableStateOf(initialPanel == NewMessagePanel.Computers) }
    var changing by
        remember(id) { mutableStateOf((initialPanel as? NewMessagePanel.ChangeComputer)?.target) }
    val shown = hosts.firstOrNull { it.id == id }
    changing?.let { target ->
        val next = hosts.firstOrNull { it.id == target }
        CompactDialog(
            onDismissRequest = { changing = null },
            title =
                stringResource(
                    R.string.destination_change_to,
                    cleanHostDisplayName(next?.name) ?: target,
                ),
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        if (attempted)
                            "The first computer may already have started this thread. Switching resets the options and starts a separate thread when you send."
                        else "Switching resets the warp, folder, worktree and model choices."
                    )
                    if (next != null) ComputerFolder(next)
                }
            },
        ) {
            DialogAction("Cancel", { changing = null })
            DialogAction(
                "Change computer",
                modifier = Modifier.testTag("confirm-computer-change"),
                enabled =
                    enabled &&
                        next != null &&
                        availability(next) != ComputerAvailability.Unavailable,
                primary = true,
                onClick = {
                    changing = null
                    onChoose(target)
                },
            )
        }
    }
    Box {
        DestinationPill(
            title =
                cleanHostDisplayName(shown?.name)
                    ?: id
                    ?: stringResource(R.string.destination_choose_computer),
            icon = ThreadGlyph.Computer,
            label = stringResource(R.string.destination_computer),
            onClick = { expanded = true },
            enabled = enabled,
            modifier = Modifier.testTag("new-thread-computer"),
        ) {
            if (shown != null) {
                val tint = if (shown.online) RiverPilotPalette.success else RiverPilotPalette.error
                Box(Modifier.size(7.dp).background(tint, CircleShape))
            }
        }
        if (expanded)
            PilotSheet(onDismiss = { expanded = false }, expandable = true) {
                SheetHeader(
                    stringResource(R.string.destination_computer),
                    { expanded = false },
                    label = stringResource(R.string.common_cancel),
                    navigationModifier = Modifier.testTag("new-thread-computer-cancel"),
                )
                Column(
                    Modifier.verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 12.dp)
                ) {
                    Column(Modifier.selectableGroup()) {
                        for (host in hosts) {
                            val state = availability(host)
                            val selected = host.id == id
                            SheetChoiceRow(
                                selected,
                                Modifier.testTag("new-thread-computer-${host.id}").selectable(
                                    selected,
                                    enabled = enabled && state != ComputerAvailability.Unavailable,
                                    role = Role.RadioButton,
                                ) {
                                    expanded = false
                                    if (!selected) {
                                        if (
                                            attempted ||
                                                id != null && options != NewThreadOptions(id)
                                        )
                                            changing = host.id
                                        else onChoose(host.id)
                                    }
                                },
                            ) {
                                Icon(
                                    painterResource(R.drawable.ic_computer),
                                    null,
                                    Modifier.size(40.dp)
                                        .background(
                                            RiverPilotPalette.ink.copy(alpha = 0.06f),
                                            CircleShape,
                                        )
                                        .padding(9.dp),
                                    tint = RiverPilotPalette.ink,
                                )
                                Column(Modifier.weight(1f)) {
                                    Text(
                                        cleanHostDisplayName(host.name) ?: host.id,
                                        style = MaterialTheme.typography.titleSmall,
                                        color =
                                            if (state == ComputerAvailability.Unavailable)
                                                RiverPilotPalette.muted
                                            else RiverPilotPalette.ink,
                                    )
                                    if (state != ComputerAvailability.Unavailable)
                                        ComputerFolder(
                                            host,
                                            if (selected) options?.cwd else null,
                                            includeId = state == ComputerAvailability.Queued,
                                        )
                                    if (state != ComputerAvailability.Ready)
                                        Text(
                                            stringResource(
                                                if (state == ComputerAvailability.Queued)
                                                    R.string.destination_queued
                                                else R.string.destination_unavailable
                                            ),
                                            style = MaterialTheme.typography.bodySmall,
                                            color = RiverPilotPalette.muted,
                                        )
                                }
                            }
                        }
                    }
                }
            }
    }
}

@Composable
internal fun FolderChoice(
    listFolder: suspend (String, String?) -> RemoteFolder,
    host: HostState,
    options: NewThreadOptions,
    enabled: Boolean,
    online: Boolean,
    onChoose: (NewThreadOptions) -> Unit,
    initialPanel: NewMessagePanel?,
) {
    var folder by
        remember(host.id) {
            mutableStateOf(
                initialPanel?.takeIf {
                    it == NewMessagePanel.Recent || it is NewMessagePanel.Browse
                }
            )
        }
    // Only an explicit cwd is known in advance. The computer resolves implicit paths at start.
    val fallback =
        stringResource(
            if (options.warp == null) R.string.destination_default_folder
            else R.string.destination_warp_folder
        )
    DestinationPill(
        title = options.cwd ?: fallback,
        icon = ThreadGlyph.Folder,
        label = stringResource(R.string.destination_folder),
        onClick = { folder = NewMessagePanel.Recent },
        enabled = enabled,
        modifier = Modifier.testTag("new-thread-folder"),
        overflow = if (options.cwd == null) TextOverflow.Ellipsis else TextOverflow.StartEllipsis,
    ) {
        Icon(ThreadGlyph.Next.image, null, Modifier.size(14.dp), tint = RiverPilotPalette.muted)
    }
    if (folder != null)
        FolderPicker(
            listFolder,
            host,
            options.cwd,
            fallback,
            online,
            folder as? NewMessagePanel.Browse,
            onDismiss = { folder = null },
        ) { path ->
            onChoose(options.copy(cwd = path))
            folder = null
        }
}

@Composable
internal fun CreationChoices(
    options: NewThreadOptions,
    enabled: Boolean,
    onChoose: (NewThreadOptions) -> Unit,
) {
    Column {
        if (options.settings != null) {
            TextButton(onClick = { onChoose(options.withModel(null)) }, enabled = enabled) {
                Text(stringResource(R.string.destination_use_default))
            }
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f).padding(end = 8.dp)) {
                Text(
                    stringResource(R.string.destination_worktree),
                    style = MaterialTheme.typography.bodyMedium,
                )
                Text(
                    stringResource(R.string.destination_worktree_hint),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            val switchLabel = stringResource(R.string.destination_worktree)
            Switch(
                checked = options.createWorktree,
                onCheckedChange = { onChoose(options.copy(createWorktree = it, branch = "")) },
                enabled = enabled,
                modifier =
                    Modifier.testTag("new-thread-worktree").semantics {
                        contentDescription = switchLabel
                    },
            )
        }
        if (options.createWorktree) {
            RiverPilotTextField(
                options.branch,
                { onChoose(options.copy(branch = it)) },
                "Branch (optional)",
                Modifier.fillMaxWidth().testTag("new-thread-branch"),
                enabled = enabled,
                maxLines = 1,
            )
        }
    }
}

/** Keep recency within each group, but put exact folder names ahead of path matches. */
internal fun recentFolderMatches(recent: List<String>, query: String): List<String> {
    val term = query.trim()
    if (term.isEmpty()) return recent.take(12)
    val (exact, other) =
        recent
            .filter { it.contains(term, ignoreCase = true) }
            .partition {
                it.trimEnd('/', '\\')
                    .substringAfterLast('/')
                    .substringAfterLast('\\')
                    .equals(term, ignoreCase = true)
            }
    return exact + other
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FolderPicker(
    listFolder: suspend (String, String?) -> RemoteFolder,
    host: HostState,
    initial: String?,
    fallback: String,
    online: Boolean,
    browser: NewMessagePanel.Browse?,
    onDismiss: () -> Unit,
    onChoose: (String?) -> Unit,
) {
    var browsing by remember(host.id) { mutableStateOf(browser != null) }
    val computer = cleanHostDisplayName(host.name) ?: host.id
    var query by remember(host.id) { mutableStateOf("") }
    var recent by remember(host.id) { mutableStateOf<List<String>>(emptyList()) }
    val matches = remember(recent, query) { recentFolderMatches(recent, query) }
    // Take one list per picker session, including the first snapshot on a cold connection.
    LaunchedEffect(host.id, host.snapshot != null) {
        recent =
            withContext(Dispatchers.Default) {
                host.snapshot
                    ?.threads
                    .orEmpty()
                    .sortedByDescending { it.lastUsedAt }
                    .map { it.cwd }
                    .filter { it.isNotBlank() }
                    .distinct()
            }
    }
    val list = rememberLazyListState()
    PilotSheet(onDismiss, dismissOnBack = !browsing) {
        BackHandler(enabled = browsing) { browsing = false }
        SheetHeader(
            computer,
            { if (browsing) browsing = false else onDismiss() },
            label = stringResource(if (browsing) R.string.docs_back else R.string.common_cancel),
        )
        Column(
            Modifier.fillMaxWidth().imePadding().padding(horizontal = RiverPilotMetrics.pageMargin),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (browsing) {
                FolderBrowser(listFolder, host.id, initial, online, browser, onChoose)
                return@Column
            }
            RiverPilotTextField(
                query,
                {
                    query = it
                    list.requestScrollToItem(0)
                },
                stringResource(R.string.folder_search_recent),
                Modifier.fillMaxWidth().testTag("recent-folder-search"),
            )
            LazyColumn(Modifier.fillMaxWidth().padding(bottom = 12.dp), state = list) {
                if (query.isBlank()) {
                    item {
                        Column {
                            SheetChoiceRow(
                                initial == null,
                                Modifier.testTag("folder-reset").selectable(
                                    selected = initial == null,
                                    role = Role.RadioButton,
                                ) {
                                    onChoose(null)
                                },
                                selectionLabel = stringResource(R.string.destination_current),
                            ) {
                                Text(fallback, Modifier.weight(1f))
                            }
                            SettingsRow(
                                Modifier.testTag("folder-browse").clickable(
                                    enabled = online,
                                    role = Role.Button,
                                ) {
                                    browsing = true
                                }
                            ) {
                                Text(
                                    stringResource(R.string.destination_browse, computer),
                                    Modifier.weight(1f),
                                    color =
                                        if (online) RiverPilotPalette.ink
                                        else RiverPilotPalette.muted,
                                )
                                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null)
                            }
                        }
                    }
                }
                if (matches.isNotEmpty())
                    item {
                        Text(
                            stringResource(R.string.destination_recents),
                            modifier = Modifier.padding(vertical = 10.dp).testTag("recent-folders"),
                            style = MaterialTheme.typography.titleSmall,
                        )
                    }
                else if (query.isNotBlank())
                    item { Text(stringResource(R.string.folder_no_matches)) }
                items(matches) { used ->
                    SheetChoiceRow(
                        initial == used,
                        Modifier.selectable(initial == used, role = Role.RadioButton) {
                            onChoose(used)
                        },
                    ) {
                        Text(used, Modifier.weight(1f))
                    }
                }
            }
        }
    }
}

@Composable
private fun FolderBrowser(
    listFolder: suspend (String, String?) -> RemoteFolder,
    host: String,
    initial: String?,
    online: Boolean,
    browser: NewMessagePanel.Browse?,
    onChoose: (String) -> Unit,
) {
    var path by remember(host) { mutableStateOf(browser?.folder?.path ?: initial) }
    var attempt by remember { mutableIntStateOf(0) }
    var folder by
        remember(host, path, attempt, online) {
            mutableStateOf(browser?.folder?.takeIf { online && path == it.path })
        }
    var failed by remember(host, path, attempt, online) { mutableStateOf(false) }
    LaunchedEffect(host, path, attempt, online) {
        if (!online || folder != null) return@LaunchedEffect
        try {
            folder = listFolder(host, path)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            failed = true
        }
    }
    val current = folder
    if (current == null) {
        if (!online) Text(stringResource(R.string.destination_offline))
        else if (failed) {
            Text(
                "Couldn’t list this folder. Check the path or update River Pilot on this computer."
            )
            TextButton(onClick = { attempt++ }) { Text("Try again") }
            if (path != null)
                TextButton(onClick = { path = null }) { Text("Browse default folder") }
        } else Text("Loading folders…")
        return
    }
    // Keep the returned path and its confirmation together, outside the scrolling children.
    Text(
        current.path,
        Modifier.fillMaxWidth()
            .heightIn(max = 84.dp)
            .verticalScroll(rememberScrollState())
            .testTag("folder-path"),
        style = MaterialTheme.typography.bodyMedium,
    )
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
        TextButton(
            onClick = { path = current.parent },
            enabled = current.parent != null,
            modifier = Modifier.weight(1f).testTag("folder-up"),
        ) {
            Text(stringResource(R.string.destination_up))
        }
        TextButton(
            onClick = { onChoose(current.path) },
            modifier = Modifier.weight(1f).testTag("folder-confirm"),
        ) {
            Text(stringResource(R.string.destination_use_folder))
        }
    }
    LazyColumn(
        Modifier.fillMaxWidth()
            .padding(bottom = 12.dp)
            .clip(RoundedCornerShape(16.dp))
            .background(RiverPilotPalette.card)
            .testTag("folder-children"),
        state = rememberLazyListState(if (browser?.folder == current) browser.firstIndex else 0),
    ) {
        itemsIndexed(current.entries) { index, entry ->
            if (index > 0) SettingsDivider()
            SettingsRow(Modifier.clickable(role = Role.Button) { path = entry.path }) {
                Text(
                    if (entry.isGitRepo) "${entry.name} · Git" else entry.name,
                    Modifier.weight(1f),
                )
                Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    stringResource(R.string.destination_open_folder),
                )
            }
        }
    }
}

@Composable
internal fun QueuedStart(
    row: QueuedThread,
    computer: String,
    busy: Boolean,
    retry: (String) -> Unit,
    discard: (String) -> Unit,
) {
    val start = row.start
    Column(Modifier.testTag("queued-thread-${start.id}")) {
        Text(
            start.prompt.ifBlank { start.attachments.joinToString { it.name } },
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        val status =
            when {
                busy -> "Updating…"
                row.failed -> "Not confirmed · Retry or discard"
                else -> "Waiting for connection"
            }
        Text("$computer · $status", style = MaterialTheme.typography.bodySmall)
        row.refusal?.takeIf { row.failed && !busy && it.isNotBlank() }?.let { HostError(it) }
        Row {
            TextButton(enabled = !busy, onClick = { retry(start.id) }) { Text("Retry") }
            TextButton(enabled = !busy, onClick = { discard(start.id) }) { Text("Discard") }
        }
    }
}
