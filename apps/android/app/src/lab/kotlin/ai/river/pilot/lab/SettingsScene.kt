package ai.river.pilot.lab

import ai.river.pilot.Appearance
import ai.river.pilot.DraftRecord
import ai.river.pilot.kit.AccountLimitWindow
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.IrohDiagnostics
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.ProviderLimits
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.ui.AccountLimitsRow
import ai.river.pilot.ui.AppearanceSection
import ai.river.pilot.ui.ComputersContent
import ai.river.pilot.ui.ConnectionDetailsContent
import ai.river.pilot.ui.DiagnosticsActions
import ai.river.pilot.ui.DraftRecoveryContent
import ai.river.pilot.ui.PilotSheet
import ai.river.pilot.ui.RecoveredDraftContent
import ai.river.pilot.ui.RiverPilotPalette
import ai.river.pilot.ui.RiverPilotTheme
import ai.river.pilot.ui.SavedConversationsContent
import ai.river.pilot.ui.SettingsComputer
import ai.river.pilot.ui.SettingsFormContent
import ai.river.pilot.ui.SettingsNavigation
import ai.river.pilot.ui.SettingsPage
import ai.river.pilot.ui.SettingsScaffold
import ai.river.pilot.ui.ThirdPartyLicensesContent
import ai.river.pilot.ui.ThirdPartyNotices
import ai.river.pilot.ui.ThreadNotificationControls
import ai.river.pilot.ui.ThreadSettingsSection
import ai.river.pilot.ui.UpdatesUnavailableRow
import ai.river.pilot.ui.connectionLabel
import ai.river.pilot.ui.notificationSummary
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.movableContentOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Density

private const val now = 1_750_000_000_000L
private val unavailable = ConnectionState.Offline("Computer unavailable")
private val sampleComputers =
    listOf(
        "studio" to "Studio Mac",
        "mini" to "Mac mini",
        "laptop" to "Laptop",
        "build" to "Build Mac",
        "test" to "Test Mac",
    )

@Composable
internal fun SettingsScene(id: String) {
    val open = LocalOpenScene.current
    val longText = LocalLongText.current
    var page by remember {
        mutableStateOf(
            when (id) {
                "storage",
                "clear-cache" -> SettingsPage.Storage
                "advanced" -> SettingsPage.ConnectionDetails
                "computers",
                "settings-many",
                "settings-offline",
                "forget-computer" -> SettingsPage.Computers
                "settings-more",
                "licenses" -> SettingsPage.About
                "notifications",
                "notifications-needs" -> SettingsPage.Notifications
                "appearance",
                "sakura" -> SettingsPage.Appearance
                "draft-recovery",
                "recovered-text" -> SettingsPage.Drafts
                else -> SettingsPage.Overview
            }
        )
    }
    var licenses by remember { mutableStateOf(id == "licenses") }
    var initialOverlay by remember { mutableStateOf<String?>(id) }
    var offline by remember { mutableStateOf(id in setOf("settings-offline", "clear-cache")) }
    var cache by remember { mutableLongStateOf(203_000L) }
    var selected by remember { mutableStateOf("studio") }
    var appearance by remember { mutableStateOf(Appearance.System) }
    val labPalette = LocalLabPalette.current
    val labBlack = LocalPureBlack.current
    val labReading = LocalReadingPercent.current
    var palette by remember(labPalette) { mutableStateOf(labPalette) }
    var black by remember(labBlack) { mutableStateOf(labBlack) }
    var reading by remember(labReading) { mutableIntStateOf(labReading) }
    var pill by remember { mutableStateOf(true) }
    var fold by remember { mutableStateOf(true) }
    var alerts by remember {
        mutableStateOf(id in setOf("settings", "notifications", "notifications-needs"))
    }
    var allowed by remember { mutableStateOf(alerts) }
    var needs by remember { mutableStateOf(true) }
    var replies by remember { mutableStateOf(id != "notifications-needs" && id != "settings") }
    var recovered by remember {
        mutableStateOf(id in setOf("settings", "draft-recovery", "recovered-text"))
    }
    val density = LocalDensity.current
    val scroll = rememberScrollState()
    val detailScroll =
        androidx.compose.runtime.key(page.scrollKey) {
            // At large type the five-computer fixture needs to start at the end of the list.
            rememberScrollState(
                if (id == "settings-many" && density.fontScale >= 1.5f) Int.MAX_VALUE else 0
            )
        }
    val hosts =
        remember(id, longText, offline) {
            val count =
                when (id) {
                    "settings-many",
                    "settings-more" -> 5
                    "computers" -> 2
                    else -> 1
                }
            sampleComputers.take(count).map { (key, name) ->
                SettingsComputer(
                    id = key,
                    name =
                        if (longText) "$name — Entwicklungsumgebung für die Umgebungsvorschau"
                        else name,
                    state = if (offline) unavailable else ConnectionState.Open,
                    online = !offline,
                    lastSeen = now - 180_000,
                    activeThreads = 7,
                    paired = key == "studio",
                    path =
                        if (key == "studio" && !offline) ai.river.pilot.kit.IrohPath.Kind.Direct
                        else null,
                )
            }
        }
    ThreadsScene("threads")
    val content: @Composable () -> Unit = {
        PilotSheet(
            onDismiss = { open("threads") },
            dismissOnBack = false,
            containerColor = RiverPilotPalette.page,
        ) {
            SettingsNavigation(page, childOpen = licenses) {
                if (licenses) {
                    BackHandler { licenses = false }
                    ThirdPartyLicensesContent(ThirdPartyNotices.State.Missing) { licenses = false }
                    return@SettingsNavigation
                }
                SettingsScaffold(
                    page = page,
                    onBack = {
                        page.parent?.let { page = it } ?: open("threads")
                        initialOverlay = null
                    },
                ) { modifier ->
                    SettingsFormContent(
                        storage = { onDetails ->
                            SavedConversationsContent(
                                cache,
                                waiting = if (offline) 2 else 0,
                                clearing = false,
                                failed = false,
                                onClear = { cache = 0L },
                                initiallyConfirming = initialOverlay == "clear-cache",
                            )
                            DiagnosticsActions(
                                status = connectionLabel(hosts.first().state),
                                onDetails = onDetails,
                                onCopy = {},
                                onReconnect = { offline = false },
                            )
                        },
                        connectionDetails = { Diagnostics(hosts.first()) },
                        modifier = modifier,
                        scroll = if (page == SettingsPage.Overview) scroll else detailScroll,
                        page = page,
                        draftCount = if (recovered) 1 else 0,
                        scanFailed = false,
                        alertSummary = {
                            notificationSummary(
                                alerts && (needs || replies),
                                allowed,
                                needs,
                                replies,
                            )
                        },
                        lastSync = if (offline) null else remember { System.currentTimeMillis() },
                        onOpen = {
                            page = it
                            initialOverlay = null
                        },
                        onLicenses = {
                            licenses = true
                            initialOverlay = null
                        },
                        notice = null,
                        waiting = 0,
                        drafts = {
                            if (recovered) {
                                RecoveredDraft(hosts.first(), initialOverlay == "recovered-text") {
                                    recovered = false
                                }
                            }
                        },
                        computers = { openDetails ->
                            ComputersContent(
                                openDetails = openDetails,
                                limits = { _, host ->
                                    AccountLimitsRow(host.name, host.online) {
                                        listOf(
                                            ProviderLimits(
                                                "Hosted",
                                                listOf(AccountLimitWindow("5h", 82)),
                                            ),
                                            ProviderLimits(
                                                "ChatGPT",
                                                listOf(AccountLimitWindow("7d", 72)),
                                            ),
                                        )
                                    }
                                },
                                hosts = hosts,
                                now = now,
                                selected = selected,
                                connectingId = null,
                                busy = false,
                                onSelect = { selected = it },
                                onAddComputer = { open("add-computer") },
                                onConnect = { open("pair-confirm") },
                                onForget = { open("welcome") },
                                onReconnect = { offline = false },
                                initiallyForgetting =
                                    "studio".takeIf { initialOverlay == "forget-computer" },
                            )
                        },
                        alerts = {
                            ThreadNotificationControls(
                                allowed = allowed,
                                enabled = alerts,
                                needsYou = needs,
                                replies = replies,
                                onEnable = {
                                    alerts = it
                                    if (it) allowed = true
                                },
                                onNeedsYou = { needs = it },
                                onReplies = { replies = it },
                                onSettings = { allowed = true },
                            )
                        },
                        updates = { UpdatesUnavailableRow() },
                        appearance = appearance,
                        palette = palette,
                        display = {
                            AppearanceSection(
                                appearance,
                                { appearance = it },
                                black,
                                { black = it },
                                palette,
                                { palette = it },
                                reading,
                                { reading = it },
                                appearanceInitiallyOpen = initialOverlay == "appearance",
                            )
                        },
                        threads = {
                            ThreadSettingsSection(pill, { pill = it }, fold, { fold = it })
                        },
                    )
                }
            }
        }
    }
    val labDark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val dark = if (appearance == Appearance.System) labDark else appearance == Appearance.Dark
    // Keep dialog and menu state when a local choice first overrides the surrounding Lab theme.
    val form = remember { movableContentOf<@Composable () -> Unit> { it() } }
    CompositionLocalProvider(
        LocalDensity provides Density(density.density, density.fontScale * reading / labReading)
    ) {
        if (dark == labDark && palette == labPalette && black == labBlack) form(content)
        else RiverPilotTheme(dark, palette, black) { form(content) }
    }
}

@Composable
private fun Diagnostics(host: SettingsComputer) {
    val endpoint = "0123456789abcdef".repeat(4)
    val relay = "https://relay.example.com/"
    val route = RiverPilotAddress.Iroh(endpoint, listOf(relay), Lookup.Public, emptyList())
    val pairing = DirectPairing(null, route, host.id, host.name, "sample-phone")
    ConnectionDetailsContent(
        pairedList = listOf(pairing),
        connection = host.state,
        lastFailure = null,
        pairingStatuses = emptyMap(),
        irohPaths =
            if (host.online) mapOf(endpoint to IrohPath(IrohPath.Kind.Direct, "192.0.2.1:49784"))
            else emptyMap(),
        endpointDiagnostics = { IrohDiagnostics(endpoint, relay, null) },
        diagnostics = emptyList(),
        now = now,
    )
}

@Composable
private fun RecoveredDraft(host: SettingsComputer, showText: Boolean, onDiscard: () -> Unit) {
    val row =
        remember(host.id) { DraftRecord("saved-review", ThreadKey(host.id, "review"), null, true) }
    DraftRecoveryContent(
        rows = listOf(row),
        hosts = listOf(HostState(host.id, host.name, host.online, host.lastSeen)),
        thread = null,
        visible = null,
        failed = false,
        onRetry = {},
        initialSelection = row.filename.takeIf { showText },
    ) { record, close ->
        RecoveredDraftContent(
            record = record,
            text = "Keep the final comparison for review.",
            attachments =
                listOf(
                    Attachment("/attachments/review.pdf", "Review notes.pdf", "application/pdf")
                ),
            pictures = null,
            ready = true,
            loading = false,
            canCopy = true,
            canDiscard = true,
            onCopy = {},
            onDiscard = {
                onDiscard()
                true
            },
            close = close,
            problem = {},
        )
    }
}
