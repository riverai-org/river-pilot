package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.Appearance
import ai.river.pilot.BuildConfig
import ai.river.pilot.PaletteChoice
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.GitHubCliStatus
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ProviderLimits
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.readingPercentRange
import androidx.compose.foundation.ScrollState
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
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberSliderState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull

@Composable
internal fun SettingsForm(
    model: AppModel,
    modifier: Modifier,
    scroll: ScrollState,
    page: SettingsPage,
    onOpen: (SettingsPage) -> Unit,
    onAddComputer: () -> Unit,
    onLicenses: () -> Unit,
) {
    val pending by model.store.pending.collectAsStateWithLifecycle()
    val records by model.recoveredDrafts.collectAsStateWithLifecycle()
    val failed by model.messageDrafts.recoveryScanFailed.collectAsStateWithLifecycle()
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val entries = remember(hosts, model.pairings) { model.knownComputerEntries(hosts) }
    val selected = if (model.isUnifiedSidebar && entries.size == 1) entries.single().id else model.orderingHost
    SettingsFormContent(
        modifier = modifier,
        scroll = scroll,
        page = page,
        onOpen = onOpen,
        draftCount = records.size,
        scanFailed = failed,
        alertSummary = { notificationSummary(model) },
        lastSync = entries.firstOrNull { it.id == selected }?.lastLiveSyncMillis,
        onLicenses = onLicenses,
        notice = model.notice,
        waiting = pending.values.sumOf { it.size },
        drafts = { DraftRecovery(model) },
        computers = { ComputersSection(model, entries, selected, onAddComputer, it) },
        alerts = { ThreadNotificationSettings(model) },
        updates = { UpdatesSettingsRows(model.updates) },
        storage = { open -> StorageSettings(model, entries, open) },
        connectionDetails = { ConnectionDetails(model) },
        appearance = model.appearance,
        palette = model.palette,
        display = {
            AppearanceSection(
                model.appearance,
                model::chooseAppearance,
                model.pureBlack,
                model::choosePureBlack,
                model.palette,
                model::choosePalette,
                model.readingPercent,
                model::chooseReadingPercent,
            )
        },
        threads = {
            ThreadSettingsSection(
                model.showRequestPill,
                model::chooseRequestPill,
                model.foldIdleThreads,
                model::chooseFoldIdleThreads,
            )
        },
    )
}

@Composable
internal fun SettingsFormContent(
    modifier: Modifier,
    scroll: ScrollState,
    page: SettingsPage,
    onOpen: (SettingsPage) -> Unit,
    draftCount: Int,
    scanFailed: Boolean,
    alertSummary: @Composable () -> String,
    lastSync: Long?,
    onLicenses: () -> Unit,
    notice: String?,
    waiting: Int,
    drafts: @Composable () -> Unit,
    computers: @Composable (openDetails: (() -> Unit)?) -> Unit,
    alerts: @Composable () -> Unit,
    updates: @Composable () -> Unit,
    storage: @Composable (onDetails: () -> Unit) -> Unit,
    connectionDetails: @Composable () -> Unit,
    appearance: Appearance,
    palette: PaletteChoice,
    display: @Composable () -> Unit,
    threads: @Composable () -> Unit,
) {
    // Connection details owns a LazyColumn. Keep the storage scroll position for Back.
    val layout =
        if (page == SettingsPage.ConnectionDetails) modifier
        else modifier.verticalScroll(scroll).padding(horizontal = 16.dp, vertical = 12.dp)
    Column(layout.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(18.dp)) {
        if (notice != null && (page == SettingsPage.Overview || page == SettingsPage.Computers)) {
            SettingsSection {
                SettingsRow {
                    Text(
                        notice,
                        color = StatusColors.waiting,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
        }
        when (page) {
            SettingsPage.Overview ->
                SettingsOverview(
                    computers = { computers { onOpen(SettingsPage.Computers) } },
                    open = onOpen,
                    alertSummary = alertSummary(),
                    appearance = if (palette == PaletteChoice.Default) appearance.label
                        else "${stringResource(palette.label)} · ${appearance.label}",
                    drafts = draftCount,
                    scanFailed = scanFailed,
                    waiting = waiting,
                    lastSync = lastSync,
                )
            SettingsPage.Computers -> computers(null)
            SettingsPage.Notifications -> alerts()
            SettingsPage.Drafts ->
                SettingsSection {
                    if (draftCount > 0 || scanFailed) Column(Modifier.padding(16.dp)) { drafts() }
                    else SettingsRow { Text(stringResource(R.string.settings_empty_drafts)) }
                }
            SettingsPage.Storage -> storage { onOpen(SettingsPage.ConnectionDetails) }
            SettingsPage.ConnectionDetails -> connectionDetails()
            SettingsPage.Appearance -> {
                display()
                threads()
            }
            SettingsPage.Threads -> threads()
            SettingsPage.About -> AboutSection(updates, onLicenses)
        }
    }
}

@Composable
internal fun AppearanceSection(
    appearance: Appearance,
    onAppearance: (Appearance) -> Unit,
    pureBlack: Boolean,
    onPureBlack: (Boolean) -> Unit,
    palette: PaletteChoice,
    onPalette: (PaletteChoice) -> Unit,
    readingPercent: Int,
    onReadingPercent: (Int) -> Unit,
    appearanceInitiallyOpen: Boolean = false,
) {
    SettingsSection {
        AppearancePicker(appearance, onAppearance, appearanceInitiallyOpen)
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("pure-black")
                .toggleable(value = pureBlack, role = Role.Switch, onValueChange = onPureBlack)
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_pure_black))
                Text(
                    stringResource(R.string.settings_pure_black_detail),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(checked = pureBlack, onCheckedChange = null)
        }
        SettingsDivider()
        PalettePicker(palette, pureBlack, onPalette)
        SettingsDivider()
        ReadingSizePicker(readingPercent, onReadingPercent)
    }
}

@Composable
internal fun ThreadSettingsSection(
    showRequestPill: Boolean,
    onRequestPill: (Boolean) -> Unit,
    foldIdleThreads: Boolean,
    onFoldIdleThreads: (Boolean) -> Unit,
) {
    SettingsSection(stringResource(R.string.tab_threads)) {
        SettingsRow(
            Modifier.testTag("settings-show-request-pill")
                .toggleable(
                    value = showRequestPill,
                    role = Role.Switch,
                    onValueChange = onRequestPill,
                )
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_show_needs))
                Caption(stringResource(R.string.settings_needs_detail))
            }
            Switch(checked = showRequestPill, onCheckedChange = null)
        }
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("fold-idle-threads")
                .toggleable(
                    value = foldIdleThreads,
                    role = Role.Switch,
                    onValueChange = onFoldIdleThreads,
                )
        ) {
            Column(Modifier.weight(1f)) {
                Text(stringResource(R.string.settings_fold_quiet))
                Caption(stringResource(R.string.settings_fold_detail))
            }
            Switch(checked = foldIdleThreads, onCheckedChange = null)
        }
    }
}

@Composable
private fun AboutSection(updates: @Composable () -> Unit, onLicenses: () -> Unit) {
    SettingsSection {
        val version = BuildConfig.VERSION_NAME
        SettingsValue(
            stringResource(R.string.settings_version),
            if (version == BuildConfig.VERSION_CODE.toString()) version
            else stringResource(R.string.settings_version_build, version, BuildConfig.VERSION_CODE),
        )
        SettingsDivider()
        updates()
        SettingsDivider()
        SettingsRow(
            Modifier.testTag("third-party-licenses")
                .clickable(role = Role.Button, onClick = onLicenses)
        ) {
            Text("Third-party licenses", Modifier.weight(1f))
            Icon(
                Icons.AutoMirrored.Filled.KeyboardArrowRight,
                null,
                Modifier.size(20.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        PublisherPage(stringResource(R.string.settings_privacy), BuildConfig.PRIVACY_URL, "privacy-policy")
        PublisherPage(stringResource(R.string.settings_support), BuildConfig.SUPPORT_URL, "support")
    }
}

@Composable
internal fun PublisherPage(label: String, url: String, tag: String) {
    if (url.isEmpty()) return
    val handler = LocalUriHandler.current
    var failed by remember(url) { mutableStateOf(false) }
    SettingsDivider()
    SettingsRow(Modifier.testTag(tag).clickable(role = Role.Button) {
        failed = runCatching { handler.openUri(url) }.isFailure
    }) {
        Text(label, Modifier.weight(1f))
        Icon(ThreadGlyph.Link.image, null, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
    }
    if (failed) SelectionContainer { Caption(url, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
}

@Composable
internal fun SettingsSection(title: String? = null, footer: String? = null, content: @Composable () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (title != null) Text(
            title, Modifier.padding(start = 16.dp).semantics { heading() },
            style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant,
        )
        Surface(
            modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp),
            color = if (colors.surface.luminance() > 0.5f) colors.surfaceContainerLowest else colors.surfaceContainer,
            contentColor = colors.onSurface,
        ) { Column { content() } }
        if (footer != null) Text(footer, Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
    }
}

@Composable
internal fun SettingsRow(modifier: Modifier = Modifier, content: @Composable RowScope.() -> Unit) {
    Row(
        modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget).padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp), content = content,
    )
}

@Composable
internal fun SettingsValue(label: String, value: String) {
    SettingsRow(Modifier.semantics(mergeDescendants = true) {}) {
        Text(label)
        Text(value, Modifier.weight(1f), color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.End)
    }
}

@Composable
internal fun SettingsDivider(start: Dp = 16.dp) = HorizontalDivider(Modifier.padding(start = start), thickness = Dp.Hairline)

/** An online computer can be reached through another computer while its own link is down. */
internal fun settingsConnectionType(paired: Boolean, directState: ConnectionState?, path: IrohPath.Kind?): Int = when {
    !paired || (directState != null && directState != ConnectionState.Open) -> R.string.settings_via_computer
    path == IrohPath.Kind.Relayed -> R.string.settings_relayed
    path == IrohPath.Kind.Direct -> R.string.settings_direct
    else -> R.string.settings_paired_directly
}

internal data class SettingsComputer(
    val id: String,
    val name: String,
    val state: ConnectionState,
    val online: Boolean,
    val lastSeen: Long,
    val activeThreads: Int?,
    val paired: Boolean,
    val directState: ConnectionState? = null,
    val path: IrohPath.Kind? = null,
    val canConnectDirectly: Boolean = false,
    val directError: String? = null,
    val githubCheck: (suspend () -> GitHubCliStatus)? = null,
)

@Composable
internal fun SettingsComputer.detail(now: Long): AnnotatedString {
    if (!online)
        return AnnotatedString(
            when {
                state == ConnectionState.Connecting -> stringResource(R.string.threads_connecting)
                lastSeen > 0 ->
                    stringResource(
                        R.string.offline_last_seen,
                        ThreadGrouping.timeAgo(lastSeen, now),
                    )
                else -> stringResource(R.string.connection_offline)
            }
        )
    val label = stringResource(R.string.settings_online)
    val route = stringResource(settingsConnectionType(paired, directState, path))
    val count = activeThreads?.let { pluralStringResource(R.plurals.settings_thread_count, it, it) }
    val separator = stringResource(R.string.conversation_detail_separator)
    val color = RiverPilotPalette.colors.success
    return buildAnnotatedString {
        withStyle(SpanStyle(color = color)) { append(label) }
        append(separator + route)
        if (count != null) append(separator + count)
    }
}

internal fun HostState.onlineInSettings(state: ConnectionState) =
    online && state == ConnectionState.Open && !hubCopy

@Composable
private fun ComputersSection(
    model: AppModel,
    entries: List<HostState>,
    selected: String,
    onAddComputer: () -> Unit,
    openDetails: (() -> Unit)?,
) {
    val statuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val paths by model.irohPaths.collectAsStateWithLifecycle()
    val connecting = model.directPairingHost?.takeUnless { model.directPairIsAutomatic }
    ComputersContent(
        hosts = entries.map { host ->
            val pairing = model.pairingFor(host.id)
            val state = effectiveHostConnection(host.id, connection, hostConnections, statuses)
            SettingsComputer(
                id = host.id,
                name = host.name,
                state = state,
                online = host.onlineInSettings(state),
                lastSeen = host.lastSeen,
                activeThreads = remember(host.snapshot?.threads) {
                    host.snapshot?.threads?.count { it.placement == Placement.Active }
                },
                paired = pairing != null,
                directState = statuses[host.id]?.state,
                path = pairing?.iroh?.endpointId?.let { paths[it]?.kind },
                canConnectDirectly = model.canConnectDirectly(host),
                directError = model.directPairErrors[host.id],
                githubCheck = if (pairing != null && host.hasCurrentSnapshot && statuses[host.id]?.state == ConnectionState.Open) {
                    remember(model.store, host.id, host.syncGeneration) { model.store.githubCliCheck(host.id) }
                } else null,
            )
        },
        now = System.currentTimeMillis(),
        selected = selected,
        openDetails = openDetails,
        connectingId = connecting,
        busy = connecting != null || model.pairingState is AppModel.PairingState.Pairing,
        onSelect = model::chooseOrderingHost,
        onAddComputer = onAddComputer,
        onConnect = { model.connectDirectly(it) },
        onForget = model::forget,
        limits = { index, computer ->
            val owner = entries[index]
            if (owner.snapshot?.capabilities?.accountLimits == true) {
                key(model.store, owner.id, owner.syncGeneration, owner.limitsRevision) {
                    val direct = computer.directState == ConnectionState.Open || statuses.isEmpty()
                    AccountLimitsRow(computer.name, computer.online && direct && owner.hasCurrentSnapshot) {
                        model.store.accountLimits(owner.id)
                    }
                }
            }
        },
        onReconnect = if (!model.connects) null else {
            {
                model.reconnect()
                model.store.resync()
            }
        },
    )
}

@Composable
internal fun AccountLimitsRow(computer: String, available: Boolean, load: suspend () -> List<ProviderLimits>?) {
    if (!available) {
        Text(
            stringResource(R.string.settings_limits_offline),
            Modifier.padding(start = 34.dp, end = 16.dp, bottom = 8.dp),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        return
    }
    var showing by remember { mutableStateOf(false) }
    SettingsLink(R.drawable.ic_settings_usage, R.string.settings_account_limits, "settings-usage") { showing = true }
    if (showing) AccountUsageSheet(computer, load, onDismiss = { showing = false })
}

@Composable
private fun AccountUsageSheet(computer: String, load: suspend () -> List<ProviderLimits>?, onDismiss: () -> Unit) {
    var refresh by remember { mutableIntStateOf(0) }
    var providers by remember(refresh) { mutableStateOf<List<ProviderLimits>?>(null) }
    LaunchedEffect(refresh) { providers = load().orEmpty() }
    PilotSheet(onDismiss) {
        val readings = providers
        SheetHeader(stringResource(R.string.settings_account_limits), onDismiss) {
            if (readings == null) {
                val label = stringResource(R.string.settings_limits_loading)
                CircularProgressIndicator(Modifier.size(20.dp).semantics { contentDescription = label }, strokeWidth = 2.dp)
            } else {
                IconButton(onClick = { refresh++ }, modifier = Modifier.size(RiverPilotMetrics.touchTarget)) {
                    Icon(Icons.Filled.Refresh, stringResource(R.string.settings_limits_refresh))
                }
            }
        }
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = RiverPilotMetrics.pageMargin).padding(bottom = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Text(computer, style = MaterialTheme.typography.bodyMedium, color = RiverPilotPalette.muted, textAlign = TextAlign.Center)
            if (readings != null && readings.isEmpty()) {
                Text(stringResource(R.string.settings_limits_unavailable), color = RiverPilotPalette.muted)
            }
            readings?.forEach { reading ->
                SheetGroup {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        ProviderUsage(reading)
                    }
                }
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
        status = try {
            withTimeoutOrNull(15_000) { check() }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            null
        }
        checking = false
    }
    val result = status.takeUnless { checking }
    val label = when (result?.state) {
        "connected" -> result.login?.takeIf { it.isNotBlank() }?.let { "Connected as @$it" } ?: "Connected"
        "notFound" -> "CLI not found"
        "signedOut" -> "Signed out"
        else -> if (checking) "Checking…" else "Status unavailable"
    }
    Column(Modifier.fillMaxWidth().padding(start = 34.dp, end = 16.dp)) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget)
                .clickable(role = Role.Button) { expanded = !expanded }
                .semantics { stateDescription = if (expanded) "Expanded" else "Collapsed" },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text("GitHub", style = MaterialTheme.typography.bodyMedium)
            Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.End)
            Icon(if (expanded) Icons.Filled.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                null, Modifier.size(18.dp))
        }
        if (expanded) {
            val format = DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
                .withLocale(LocalConfiguration.current.locales[0]).withZone(ZoneId.systemDefault())
            fun localTime(at: String?) = at?.let { runCatching { format.format(Instant.parse(it)) }.getOrNull() }
            val details = listOfNotNull(
                when (result?.state) {
                    "connected" -> null
                    "notFound" -> "Install GitHub CLI (gh) on this computer and make sure River Pilot can find it on PATH."
                    "signedOut" -> "Run gh auth login in a terminal on this computer, then check again."
                    else -> if (checking) null else "Check this computer’s connection to GitHub and run gh auth status there."
                },
                result?.version?.let { "GitHub CLI: $it" },
                result?.path?.let { "Path: $it" },
                result?.let { "Last successful PR sync: ${localTime(it.lastSyncAt) ?: "Not recorded"}" },
                localTime(result?.checkedAt)?.let { "Checked: $it" },
            )
            for (detail in details) Text(detail, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            TextButton(onClick = { checking = true }, enabled = !checking, contentPadding = PaddingValues(0.dp)) {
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
    val formatter = remember { DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withZone(ZoneId.systemDefault()) }
    Text(reading.provider, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium)
    if (reading.windows.isNullOrEmpty() && reading.credits == null) {
        val label = if (reading.windows == null) R.string.settings_limits_unavailable else R.string.settings_limits_empty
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
        Column(Modifier.semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(5.dp)) {
            FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                val name = window.pool?.let { stringResource(R.string.settings_limits_pool_window, it, window.label) }
                Text(name ?: window.label, Modifier.padding(end = 8.dp), style = MaterialTheme.typography.bodyMedium)
                val amount = if (expired) stringResource(R.string.settings_limits_expired)
                    else stringResource(R.string.settings_limits_remaining, window.remainingPercent)
                Text(amount, style = MaterialTheme.typography.labelLarge)
            }
            if (!expired) {
                Box(Modifier.fillMaxWidth().height(4.dp).background(RiverPilotPalette.inset, CircleShape)) {
                    Spacer(Modifier.fillMaxWidth(window.remainingPercent / 100f).height(4.dp).background(RiverPilotPalette.ink, CircleShape))
                }
                window.reset?.let {
                    Text(stringResource(R.string.settings_limits_reset, formatter.format(it)), style = style, color = secondary)
                }
            }
        }
    }
    reading.credits?.let { credits ->
        val value = when {
            credits.unlimited -> stringResource(R.string.settings_limits_unlimited)
            credits.balance != null -> credits.balance.orEmpty()
            credits.hasCredits -> stringResource(R.string.settings_limits_available)
            else -> stringResource(R.string.settings_limits_none)
        }
        FlowRow(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, horizontalArrangement = Arrangement.SpaceBetween) {
            Text(stringResource(R.string.settings_limits_credits), Modifier.padding(end = 8.dp), style = MaterialTheme.typography.bodyMedium)
            Text(value, style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
internal fun ComputersContent(
    hosts: List<SettingsComputer>,
    now: Long,
    selected: String,
    connectingId: String?,
    busy: Boolean,
    onSelect: (String) -> Unit,
    onAddComputer: () -> Unit,
    onConnect: (String) -> Unit,
    onForget: (String) -> Unit,
    onReconnect: (() -> Unit)?,
    openDetails: (() -> Unit)? = null,
    initiallyForgetting: String? = null,
    limits: @Composable (Int, SettingsComputer) -> Unit = { _, _ -> },
) {
    if (openDetails != null) {
        SettingsSection(stringResource(R.string.settings_computers)) {
            if (hosts.isNotEmpty()) {
                val index = hosts.indexOfFirst { it.id == selected }
                val current = hosts.getOrNull(index)
                ComputerSummary(hosts, current, ThreadGrouping.isAllHosts(selected), now, openDetails)
                if (current != null && current.paired) limits(index, current)
            }
            SettingsLink(
                R.drawable.ic_settings_add,
                R.string.settings_add_computer,
                "add-computer",
                divider = hosts.isNotEmpty(),
                onClick = onAddComputer,
            )
        }
        return
    }
    var forgettingId by rememberSaveable { mutableStateOf(initiallyForgetting) }
    val forgettingName = hosts.firstOrNull { it.id == forgettingId }?.name
    SettingsSection(footer = stringResource(R.string.settings_scope).takeIf { hosts.size > 1 }) {
        if (hosts.isEmpty()) {
            SettingsRow {
                Text("Open River Pilot on a paired computer to connect.", color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        Column(Modifier.selectableGroup()) {
            if (hosts.size > 1) {
                val unified = ThreadGrouping.isAllHosts(selected)
                SettingsRow(Modifier.testTag("settings-computer-all").selectable(
                    unified, role = Role.RadioButton, onClick = { onSelect(ThreadGrouping.ALL_HOSTS) },
                )) {
                    Text(stringResource(R.string.sidebar_all_computers), Modifier.weight(1f))
                    if (unified) Icon(Icons.Filled.Check, null, Modifier.size(18.dp))
                }
                SettingsDivider()
            }
            hosts.forEachIndexed { index, host ->
                if (index > 0) SettingsDivider()
                val direct = host.paired
                val state = host.state
                val online = host.online
                val dotColor =
                    when {
                        online -> StatusColors.online
                        state == ConnectionState.Connecting -> RiverPilotPalette.subtle
                        else -> MaterialTheme.colorScheme.outline
                    }
                BoxWithConstraints(Modifier.fillMaxWidth()) {
                    val stack = maxWidth < 270.dp * LocalDensity.current.fontScale
                    val forget: @Composable () -> Unit = {
                        TextButton(
                            onClick = { forgettingId = host.id },
                            modifier = Modifier.testTag("forget-computer-${host.id}"),
                        ) { Text("Forget", color = MaterialTheme.colorScheme.error) }
                    }
                    Column {
                        SettingsRow(Modifier.testTag("settings-computer-${host.id}").selectable(
                            selected == host.id, role = Role.RadioButton, onClick = { onSelect(host.id) },
                        )) {
                            Spacer(Modifier.size(8.dp).background(dotColor, CircleShape))
                            Column(Modifier.weight(1f)) {
                                Text(host.name, style = MaterialTheme.typography.bodyLarge)
                                Text(host.detail(now), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            if (selected == host.id && hosts.size > 1) Icon(Icons.Filled.Check, null, Modifier.size(18.dp))
                            if (direct && !stack) forget()
                        }
                        if (direct && stack) Box(Modifier.padding(start = 16.dp)) { forget() }
                    }
                }
                if (selected == host.id && host.paired) limits(index, host)
                host.githubCheck?.let { check -> key(host.id, check) { GitHubCliRow(check) } }
                val connecting = connectingId == host.id
                val offerDirect = host.canConnectDirectly || connecting
                val directError = host.directError?.takeIf { !direct }
                if (offerDirect || directError != null) {
                    Column(Modifier.fillMaxWidth().padding(start = 34.dp, end = 16.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        if (offerDirect) {
                            Text("Pairs this phone directly with this computer so it works even when your desktop is off.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            TextButton(
                                onClick = { onConnect(host.id) },
                                enabled = !connecting && !busy,
                                contentPadding = PaddingValues(horizontal = 0.dp, vertical = 4.dp),
                                modifier = Modifier.testTag("connect-directly-${host.id}"),
                            ) {
                                if (connecting) {
                                    CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                                    Spacer(Modifier.size(8.dp))
                                    Text("Connecting…")
                                } else {
                                    Text("Connect directly")
                                }
                            }
                        }
                        directError?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error, modifier = Modifier.testTag("connect-directly-error-${host.id}")) }
                    }
                }
            }
        }
        if (hosts.isNotEmpty()) SettingsDivider()
        SettingsRow(Modifier.testTag("add-computer").clickable(role = Role.Button, onClick = onAddComputer)) {
            Text(stringResource(R.string.settings_add_computer), Modifier.weight(1f))
            Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (onReconnect != null) {
            SettingsDivider()
            SettingsRow(
                Modifier.testTag("settings-reconnect").clickable(role = Role.Button, onClick = onReconnect),
            ) {
                Text(stringResource(if (hosts.size > 1) R.string.settings_reconnect_all else R.string.settings_reconnect), Modifier.weight(1f))
                Icon(Icons.Filled.Refresh, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
    if (forgettingId != null && forgettingName != null) {
        val targetId = forgettingId!!
        CompactDialog(
            onDismissRequest = { forgettingId = null },
            title = "Forget $forgettingName?",
            text = { Text("You’ll need to pair this phone again before it can reconnect.") },
        ) {
            DialogAction("Keep", onClick = { forgettingId = null })
            DialogAction(
                "Forget",
                onClick = {
                    forgettingId = null
                    onForget(targetId)
                },
                modifier = Modifier.testTag("forget-computer-confirm"),
                primary = true,
                destructive = true,
            )
        }
    }
}

@Composable
private fun PalettePicker(current: PaletteChoice, pureBlack: Boolean, onSelect: (PaletteChoice) -> Unit) {
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    SettingsValue(stringResource(R.string.settings_theme), stringResource(current.label))
    LazyRow(
        Modifier.fillMaxWidth().selectableGroup().testTag("palette-picker"),
        state = rememberLazyListState(initialFirstVisibleItemIndex = current.ordinal),
        contentPadding = PaddingValues(start = 12.dp, end = 12.dp, bottom = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        items(PaletteChoice.entries) { choice ->
            val selected = choice == current
            val colors = remember(choice, dark, pureBlack) { choice.colors(dark, pureBlack) }
            val shape = RoundedCornerShape(12.dp)
            Column(
                Modifier.testTag("palette-${choice.name}")
                    .selectable(selected, role = Role.RadioButton, onClick = { onSelect(choice) })
                    .padding(4.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Column(
                    Modifier.background(colors.page, shape)
                        .border(if (selected) 2.dp else 1.dp, if (selected) colors.accent else colors.border, shape)
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(Modifier.size(76.dp, 18.dp), verticalAlignment = Alignment.CenterVertically) {
                        Spacer(Modifier.size(8.dp).background(colors.unread, CircleShape))
                        Spacer(Modifier.padding(start = 6.dp).size(36.dp, 5.dp).background(colors.muted, CircleShape))
                        if (selected) Icon(Icons.Filled.Check, null, Modifier.padding(start = 6.dp).size(18.dp), tint = colors.accent)
                    }
                    Box(Modifier.size(76.dp, 24.dp).background(colors.canvas, RoundedCornerShape(6.dp)).padding(5.dp)) {
                        Spacer(Modifier.align(Alignment.CenterEnd).size(46.dp, 14.dp).background(colors.selected, CircleShape))
                    }
                }
                Text(stringResource(choice.label), style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}

@Composable
private fun ReadingSizePicker(current: Int, onSelect: (Int) -> Unit) {
    // Keep the slider still while dragging. Only its sample scales until the gesture finishes.
    val slider = rememberSliderState(
        value = current.toFloat(),
        trackRange = readingPercentRange.first.toFloat()..readingPercentRange.last.toFloat(),
        steps = readingPercentRange.count() - 2,
    )
    val preview = slider.value.roundToInt()
    val label = stringResource(R.string.settings_reading_size)
    val percent = stringResource(R.string.settings_reading_percent, preview)
    SettingsValue(label, percent)
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 12.dp)) {
        Slider(
            state = slider,
            onValueChange = { slider.value = it },
            onValueChangeFinished = { onSelect(slider.value.roundToInt()) },
            modifier = Modifier.testTag("reading-size").semantics {
                contentDescription = label
                stateDescription = percent
            },
        )
        val density = LocalDensity.current
        CompositionLocalProvider(LocalDensity provides Density(density.density, density.fontScale * preview / current)) {
            Text(
                stringResource(R.string.settings_reading_sample),
                modifier = Modifier.testTag("reading-sample").fillMaxWidth()
                    .background(ConversationColors.page, RoundedCornerShape(12.dp)).padding(12.dp),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

private val Appearance.label: String get() = if (this == Appearance.System) "Automatic" else name

@Composable
private fun AppearancePicker(current: Appearance, onSelect: (Appearance) -> Unit, initiallyOpen: Boolean) {
    var open by remember { mutableStateOf(initiallyOpen) }
    SettingsRow(Modifier.clickable(role = Role.DropdownList, onClick = { open = true })) {
        Text("Appearance", Modifier.weight(1f))
        Text(current.label, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Box {
            Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            PilotMenu(open, { open = false }) {
                Appearance.entries.forEach { mode ->
                    PilotMenuItem(
                        null, mode.label,
                        modifier = Modifier.testTag("appearance-${mode.name}"),
                        selected = mode == current,
                        onClick = { open = false; onSelect(mode) },
                    )
                }
            }
        }
    }
}
