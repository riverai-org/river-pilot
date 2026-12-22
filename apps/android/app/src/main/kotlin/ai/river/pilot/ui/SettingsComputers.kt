package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.GitHubCliStatus
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ProviderLimits
import android.text.format.DateFormat
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull

/** An online computer can be reached through another computer while its own link is down. */
internal fun settingsConnectionType(
    paired: Boolean,
    directState: ConnectionState?,
    path: IrohPath.Kind?,
): Int =
    when {
        !paired || (directState != null && directState != ConnectionState.Open) ->
            R.string.settings_via_computer
        path == IrohPath.Kind.Relayed -> R.string.settings_relayed
        path == IrohPath.Kind.Direct -> R.string.settings_direct
        else -> R.string.settings_paired_directly
    }

internal data class SettingsComputer(
    val id: String,
    val name: String,
    val state: ConnectionState,
    val online: Boolean,
    val lastSeen: Long = 0,
    val activeThreads: Int? = null,
    val paired: Boolean = false,
    val directState: ConnectionState? = null,
    val path: IrohPath.Kind? = null,
    val canConnectDirectly: Boolean = false,
    val directError: String? = null,
    val githubCheck: (suspend () -> GitHubCliStatus)? = null,
    val lastSync: Long? = null,
    val syncing: Boolean = false,
    val supportsLimits: Boolean = false,
    val loadLimits: (suspend () -> List<ProviderLimits>?)? = null,
) {
    val status
        get() =
            when {
                online -> R.string.settings_online
                state == ConnectionState.Connecting -> R.string.connection_connecting
                else -> R.string.connection_offline
            }

    @Composable
    fun dotColor() =
        when {
            online -> StatusColors.online
            state == ConnectionState.Connecting -> RiverPilotPalette.subtle
            else -> MaterialTheme.colorScheme.outline
        }
}

internal fun HostState.onlineInSettings(state: ConnectionState) =
    online && state == ConnectionState.Open && !hubCopy

@Composable
internal fun ComputersSection(
    model: AppModel,
    entries: List<HostState>,
    onComputer: (String) -> Unit,
    onAddComputer: () -> Unit,
) {
    val statuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val routes by model.store.hostConnections.collectAsStateWithLifecycle()
    ComputersContent(
        hosts =
            entries.map { host ->
                val state = effectiveHostConnection(host.id, connection, routes, statuses)
                SettingsComputer(host.id, host.name, state, host.onlineInSettings(state))
            },
        onComputer = onComputer,
        onAddComputer = onAddComputer,
        onReconnect =
            if (!model.connects) null
            else {
                {
                    model.reconnect()
                    model.store.resync()
                }
            },
    )
}

@Composable
internal fun ComputersContent(
    hosts: List<SettingsComputer>,
    onComputer: (String) -> Unit,
    onAddComputer: () -> Unit,
    onReconnect: (() -> Unit)?,
) {
    SettingsSection(stringResource(R.string.settings_paired_computers)) {
        if (hosts.isEmpty())
            SettingsRow {
                Text(
                    "Open River Pilot on a paired computer to connect.",
                    color = RiverPilotPalette.muted,
                )
            }
        hosts.forEachIndexed { index, host ->
            if (index > 0) SettingsDivider(46.dp)
            key(host.id) {
                SettingsRow(
                    Modifier.testTag("settings-computer-${host.id}").clickable(role = Role.Button) {
                        onComputer(host.id)
                    }
                ) {
                    Icon(ThreadGlyph.Computer.image, null, Modifier.size(20.dp))
                    BoxWithConstraints(Modifier.weight(1f)) {
                        val stacked = maxWidth < 145.dp * LocalDensity.current.fontScale
                        val status: @Composable () -> Unit = {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Spacer(Modifier.size(7.dp).background(host.dotColor(), CircleShape))
                                Caption(stringResource(host.status))
                            }
                        }
                        if (stacked)
                            Column {
                                Text(
                                    host.name,
                                    style = MaterialTheme.typography.bodyLarge,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                status()
                            }
                        else
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Text(
                                    host.name,
                                    Modifier.weight(1f),
                                    style = MaterialTheme.typography.bodyLarge,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                status()
                            }
                    }
                    Chevron()
                }
            }
        }
        SettingsDivider(0.dp)
        BoxWithConstraints(Modifier.fillMaxWidth()) {
            if (onReconnect == null)
                ComputerAction(Modifier.fillMaxWidth(), onAddComputer, add = true)
            else if (maxWidth < 300.dp * LocalDensity.current.fontScale) {
                Column {
                    ComputerAction(Modifier.fillMaxWidth(), onAddComputer, add = true)
                    SettingsDivider(0.dp)
                    ComputerAction(Modifier.fillMaxWidth(), onReconnect, add = false)
                }
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    ComputerAction(Modifier.weight(1f), onAddComputer, add = true)
                    Spacer(
                        Modifier.width(0.5.dp)
                            .height(20.dp)
                            .background(MaterialTheme.colorScheme.outlineVariant)
                    )
                    ComputerAction(Modifier.weight(1f), onReconnect, add = false)
                }
            }
        }
    }
}

@Composable
private fun ComputerAction(modifier: Modifier, onClick: () -> Unit, add: Boolean) {
    Row(
        modifier
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .testTag(if (add) "add-computer" else "settings-reconnect")
            .clickable(role = Role.Button, onClick = onClick)
            .padding(6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(7.dp, Alignment.CenterHorizontally),
    ) {
        if (add) Icon(painterResource(R.drawable.ic_settings_add), null, Modifier.size(18.dp))
        else Icon(Icons.Filled.Refresh, null, Modifier.size(18.dp))
        Text(
            stringResource(
                if (add) R.string.settings_add_computer else R.string.settings_reconnect_all
            ),
            style = MaterialTheme.typography.labelLarge,
        )
    }
}

@Composable
internal fun ComputerSettings(model: AppModel, id: String, onBack: () -> Unit) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val owner =
        remember(hosts, model.pairings, id) {
            model.knownComputerEntries(hosts).firstOrNull { it.id == id }
        }
    if (owner == null) {
        LaunchedEffect(id) { onBack() }
        return
    }
    val statuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val routes by model.store.hostConnections.collectAsStateWithLifecycle()
    val paths by model.irohPaths.collectAsStateWithLifecycle()
    val pairing = model.pairingFor(id)
    val state = effectiveHostConnection(id, connection, routes, statuses)
    val online = owner.onlineInSettings(state)
    val direct = statuses[id]?.state
    val ready =
        pairing != null &&
            online &&
            owner.hasCurrentSnapshot &&
            (direct == ConnectionState.Open || statuses.isEmpty())
    val supportsLimits = owner.snapshot?.capabilities?.accountLimits == true
    val connecting = model.directPairingHost?.takeUnless { model.directPairIsAutomatic }
    val host =
        SettingsComputer(
            id,
            owner.name,
            state,
            online,
            lastSeen = owner.lastSeen,
            activeThreads =
                remember(owner.snapshot?.threads) {
                    owner.snapshot?.threads?.count { it.placement == Placement.Active }
                },
            paired = pairing != null,
            directState = direct,
            path = pairing?.iroh?.endpointId?.let { paths[it]?.kind },
            canConnectDirectly = model.canConnectDirectly(owner),
            directError = model.directPairErrors[id],
            lastSync = owner.lastLiveSyncMillis,
            syncing = owner.syncing,
            githubCheck =
                if (ready && direct == ConnectionState.Open) {
                    remember(model.store, id, owner.syncGeneration) {
                        model.store.githubCliCheck(id)
                    }
                } else null,
            supportsLimits = supportsLimits,
            // The callback identifies one live account on one connection. Invalidation drops both
            // the reading and its in-flight request, even if a resync finishes between frames.
            loadLimits =
                if (ready && supportsLimits) {
                    remember(model.store, id, owner.syncGeneration, owner.limitsRevision) {
                        suspend { model.store.accountLimits(id) }
                    }
                } else null,
        )
    ComputerDetails(
        host,
        onBack,
        onRefresh = {
            if (online) model.store.resync(id)
            if (pairing != null && (!online || (direct != null && direct != ConnectionState.Open)))
                model.reconnect(id)
        },
        onConnect = { model.connectDirectly(id, fromSettings = true) },
        onForget = {
            model.forget(id)
            onBack()
        },
        connecting = connecting == id,
        busy = connecting != null || model.pairingState is AppModel.PairingState.Pairing,
    )
}

@Composable
internal fun ComputerDetails(
    host: SettingsComputer,
    onBack: () -> Unit,
    onRefresh: () -> Unit,
    onConnect: () -> Unit,
    onForget: () -> Unit,
    connecting: Boolean = false,
    busy: Boolean = false,
    initiallyForgetting: Boolean = false,
) =
    key(host.id) {
        val load = host.loadLimits?.takeIf { host.paired && host.online && !host.syncing }
        var providers by remember(load) { mutableStateOf<List<ProviderLimits>?>(null) }
        LaunchedEffect(load) {
            if (load != null) providers = withTimeoutOrNull(15_000) { load() }.orEmpty()
        }
        val loading = load != null && providers == null
        val refreshing = host.syncing || loading
        SettingsScaffold(
            host.name,
            onBack,
            action = {
                HeaderButton(
                    "settings-computer-refresh",
                    HeaderSlot.Single,
                    onRefresh,
                    enabled = !refreshing && !connecting && (host.online || host.paired),
                ) {
                    if (refreshing) {
                        val label =
                            stringResource(
                                if (loading) R.string.settings_limits_loading
                                else R.string.connection_syncing
                            )
                        CircularProgressIndicator(
                            Modifier.size(20.dp).semantics { contentDescription = label },
                            strokeWidth = 2.dp,
                        )
                    } else
                        Icon(
                            Icons.Filled.Refresh,
                            stringResource(R.string.settings_limits_refresh),
                            Modifier.size(21.dp),
                        )
                }
            },
        ) { modifier ->
            Column(
                modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(18.dp),
            ) {
                SettingsSection(stringResource(R.string.settings_connection)) {
                    ComputerConnection(host)
                    host.githubCheck?.let { check ->
                        SettingsDivider(46.dp)
                        key(check) { GitHubCliRow(check) }
                    }
                }
                if (host.paired) {
                    if (host.supportsLimits) {
                        SettingsSection(stringResource(R.string.settings_account_limits)) {
                            val readings = providers.orEmpty()
                            if (readings.isEmpty()) {
                                val label =
                                    when {
                                        refreshing -> R.string.settings_limits_loading
                                        load == null -> R.string.settings_limits_offline
                                        else -> R.string.settings_limits_unavailable
                                    }
                                SettingsRow { Caption(stringResource(label)) }
                            }
                            readings.forEachIndexed { index, reading ->
                                if (index > 0) SettingsDivider()
                                Column(
                                    Modifier.fillMaxWidth()
                                        .padding(horizontal = 16.dp, vertical = 14.dp)
                                ) {
                                    ProviderUsage(reading)
                                }
                            }
                        }
                    }
                    ForgetComputer(host, initiallyForgetting, onForget)
                } else {
                    val offer = host.canConnectDirectly || connecting
                    if (offer || host.directError != null) {
                        SettingsSection(
                            footer =
                                if (offer)
                                    stringResource(R.string.settings_connect_detail, host.name)
                                else null
                        ) {
                            if (offer)
                                SettingsRow(
                                    Modifier.testTag("connect-directly-${host.id}")
                                        .clickable(
                                            role = Role.Button,
                                            enabled = !busy && !connecting,
                                            onClick = onConnect,
                                        )
                                ) {
                                    if (connecting)
                                        CircularProgressIndicator(
                                            Modifier.size(20.dp),
                                            strokeWidth = 2.dp,
                                        )
                                    else Icon(ThreadGlyph.Link.image, null, Modifier.size(20.dp))
                                    Text(
                                        stringResource(
                                            if (connecting) R.string.threads_connecting
                                            else R.string.settings_connect_directly
                                        ),
                                        Modifier.weight(1f),
                                    )
                                    if (!connecting) Chevron()
                                }
                            host.directError?.let {
                                Text(
                                    it,
                                    Modifier.testTag("connect-directly-error-${host.id}")
                                        .padding(16.dp),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.error,
                                )
                            }
                        }
                    }
                }
            }
        }
    }

@Composable
private fun ComputerConnection(host: SettingsComputer) {
    Row(
        Modifier.fillMaxWidth()
            .semantics(mergeDescendants = true) {}
            .padding(horizontal = 16.dp, vertical = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(Modifier.size(20.dp)) {
            Icon(ThreadGlyph.Computer.image, null, Modifier.size(20.dp))
            Spacer(
                Modifier.align(Alignment.BottomEnd)
                    .size(10.dp)
                    .background(host.dotColor(), CircleShape)
                    .border(1.5.dp, RiverPilotPalette.card, CircleShape)
            )
        }
        BoxWithConstraints(Modifier.weight(1f)) {
            val count =
                host.activeThreads?.let {
                    pluralStringResource(R.plurals.settings_thread_count, it, it)
                }
            val stacked = maxWidth < 265.dp * LocalDensity.current.fontScale
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    val route =
                        if (host.online)
                            stringResource(R.string.conversation_detail_separator) +
                                stringResource(
                                    settingsConnectionType(host.paired, host.directState, host.path)
                                )
                        else ""
                    Text(
                        stringResource(host.status) + route,
                        style = MaterialTheme.typography.titleSmall,
                    )
                    if (!host.online && host.lastSeen > 0)
                        Caption(
                            stringResource(
                                R.string.offline_last_seen,
                                timeAgo(host.lastSeen, System.currentTimeMillis()),
                            )
                        )
                    if (host.lastSync != null) Caption(lastSyncLabel(host.lastSync))
                    else if (host.online)
                        Caption(
                            stringResource(
                                if (host.syncing) R.string.connection_syncing
                                else R.string.settings_not_synced
                            )
                        )
                    if (stacked && count != null) Caption(count)
                }
                if (!stacked && count != null) Caption(count)
            }
        }
    }
}

@Composable
private fun GitHubCliRow(check: suspend () -> GitHubCliStatus) {
    var expanded by remember { mutableStateOf(false) }
    var checking by remember { mutableStateOf(true) }
    var status by remember { mutableStateOf<GitHubCliStatus?>(null) }
    LaunchedEffect(checking) {
        if (!checking) return@LaunchedEffect
        status =
            try {
                withTimeoutOrNull(15_000) { check() }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                null
            }
        checking = false
    }
    val result = status.takeUnless { checking }
    val label =
        when (result?.state) {
            "connected" -> "Connected"
            "notFound" -> "CLI not found"
            "signedOut" -> "Signed out"
            else -> if (checking) "Checking…" else "Status unavailable"
        }
    SettingsRow(
        Modifier.clickable(role = Role.Button) { expanded = !expanded }
            .semantics { stateDescription = if (expanded) "Expanded" else "Collapsed" }
    ) {
        Icon(ThreadGlyph.PullRequest.image, null, Modifier.size(20.dp))
        BoxWithConstraints(Modifier.weight(1f)) {
            if (maxWidth < 180.dp * LocalDensity.current.fontScale)
                Column {
                    Text("GitHub")
                    Caption(label)
                }
            else
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("GitHub", Modifier.weight(1f))
                    Caption(label)
                }
        }
        if (expanded) Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(18.dp))
        else Chevron()
    }
    if (expanded) {
        Column(Modifier.fillMaxWidth().padding(start = 46.dp, end = 16.dp)) {
            val format =
                DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
                    .withLocale(LocalConfiguration.current.locales[0])
                    .withZone(ZoneId.systemDefault())
            fun localTime(at: String?) =
                at?.let { runCatching { format.format(Instant.parse(it)) }.getOrNull() }
            val details =
                listOfNotNull(
                    when (result?.state) {
                        "connected" ->
                            result.login?.takeIf { it.isNotBlank() }?.let { "Connected as @$it" }
                        "notFound" ->
                            "Install GitHub CLI (gh) on this computer and make sure River Pilot can find it on PATH."
                        "signedOut" ->
                            "Run gh auth login in a terminal on this computer, then check again."
                        else ->
                            if (checking) null
                            else
                                "Check this computer’s connection to GitHub and run gh auth status there."
                    },
                    result?.version?.let { "GitHub CLI: $it" },
                    result?.path?.let { "Path: $it" },
                    result?.let {
                        "Last successful PR sync: ${localTime(it.lastSyncAt) ?: "Not recorded"}"
                    },
                    localTime(result?.checkedAt)?.let { "Checked: $it" },
                )
            for (detail in details) Text(
                detail,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            TextButton(
                onClick = { checking = true },
                enabled = !checking,
                contentPadding = PaddingValues(0.dp),
            ) {
                Text("Check again")
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ProviderUsage(reading: ProviderLimits) {
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val style = MaterialTheme.typography.bodySmall
    val locale = LocalConfiguration.current.locales[0]
    val use24Hour = DateFormat.is24HourFormat(LocalContext.current)
    val formatter =
        remember(locale, use24Hour) {
            val pattern =
                DateFormat.getBestDateTimePattern(locale, if (use24Hour) "MMMdHm" else "MMMdhm")
            DateTimeFormatter.ofPattern(pattern, locale).withZone(ZoneId.systemDefault())
        }
    Text(
        reading.provider,
        Modifier.semantics { heading() },
        style = MaterialTheme.typography.titleSmall,
    )
    if (reading.windows.isNullOrEmpty() && reading.credits == null) {
        val label =
            if (reading.windows == null) R.string.settings_limits_unavailable
            else R.string.settings_limits_empty
        Text(stringResource(label), style = style, color = secondary)
    }
    // A reset invalidates the reading. Only Refresh can establish the new balance.
    var asOf by remember(reading) { mutableStateOf(Instant.now()) }
    LaunchedEffect(reading) {
        for (reset in reading.windows.orEmpty().mapNotNull { it.reset }.distinct().sorted()) {
            if (reset <= asOf) continue
            delay(Duration.between(Instant.now(), reset).toMillis())
            asOf = maxOf(reset, Instant.now())
        }
    }
    reading.windows.orEmpty().forEach { window ->
        val expired = window.reset?.let { it <= asOf } == true
        Column(
            Modifier.fillMaxWidth().padding(top = 10.dp).semantics(mergeDescendants = true) {},
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            val name =
                window.pool?.let {
                    stringResource(R.string.settings_limits_pool_window, it, window.label)
                } ?: window.label
            val amount =
                if (expired) stringResource(R.string.settings_limits_expired)
                else stringResource(R.string.settings_limits_remaining, window.remainingPercent)
            val reset =
                window.reset
                    ?.takeUnless { expired }
                    ?.let { stringResource(R.string.settings_limits_reset, formatter.format(it)) }
            BoxWithConstraints(Modifier.fillMaxWidth()) {
                if (
                    maxWidth < 270.dp * LocalDensity.current.fontScale ||
                        window.pool != null ||
                        reset == null
                ) {
                    Column {
                        FlowRow(
                            Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                name,
                                Modifier.padding(end = 8.dp),
                                style = MaterialTheme.typography.labelLarge,
                            )
                            Text(amount, style = MaterialTheme.typography.labelLarge)
                        }
                        if (reset != null) Caption(reset)
                    }
                } else
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            name,
                            Modifier.widthIn(
                                    min = 31.dp,
                                    max = this@BoxWithConstraints.maxWidth * 0.3f,
                                )
                                .padding(end = 6.dp),
                            style = MaterialTheme.typography.labelLarge,
                        )
                        Caption(reset, Modifier.weight(1f).padding(end = 6.dp))
                        Text(amount, style = MaterialTheme.typography.labelLarge)
                    }
            }
            if (!expired) {
                Box(
                    Modifier.fillMaxWidth()
                        .height(4.dp)
                        .background(RiverPilotPalette.inset, CircleShape)
                ) {
                    Spacer(
                        Modifier.fillMaxWidth(window.remainingPercent / 100f)
                            .height(4.dp)
                            .background(RiverPilotPalette.ink, CircleShape)
                    )
                }
            }
        }
    }
    reading.credits?.let { credits ->
        val value =
            when {
                credits.unlimited -> stringResource(R.string.settings_limits_unlimited)
                credits.balance != null -> credits.balance.orEmpty()
                credits.hasCredits -> stringResource(R.string.settings_limits_available)
                else -> stringResource(R.string.settings_limits_none)
            }
        FlowRow(
            Modifier.fillMaxWidth().padding(top = 14.dp).semantics(mergeDescendants = true) {},
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                stringResource(R.string.settings_limits_credits),
                Modifier.padding(end = 8.dp),
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(value, style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
private fun ForgetComputer(
    host: SettingsComputer,
    initiallyForgetting: Boolean,
    onForget: () -> Unit,
) {
    var confirming by rememberSaveable(host.id) { mutableStateOf(initiallyForgetting) }
    SettingsSection(footer = stringResource(R.string.settings_forget_detail)) {
        SettingsRow(
            Modifier.testTag("forget-computer-${host.id}").clickable(role = Role.Button) {
                confirming = true
            }
        ) {
            Text(stringResource(R.string.settings_forget), color = MaterialTheme.colorScheme.error)
        }
    }
    if (confirming) {
        CompactDialog(
            onDismissRequest = { confirming = false },
            title = "Forget ${host.name}?",
            text = { Text("You’ll need to pair this phone again before it can reconnect.") },
        ) {
            DialogAction("Keep", onClick = { confirming = false })
            DialogAction(
                "Forget",
                onClick = {
                    confirming = false
                    onForget()
                },
                modifier = Modifier.testTag("forget-computer-confirm"),
                primary = true,
                destructive = true,
            )
        }
    }
}
