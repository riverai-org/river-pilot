package ai.river.pilot

import ai.river.pilot.kit.ApkDownloadClient
import ai.river.pilot.kit.BriefDetail
import ai.river.pilot.kit.ConnectionNotice
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardStore
import ai.river.pilot.kit.DocRef
import ai.river.pilot.kit.DocsStore
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectLink
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.EndpointFate
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.ImportantThreads
import ai.river.pilot.kit.MergeMethod
import ai.river.pilot.kit.PlanBuild
import ai.river.pilot.kit.PlanDetail
import ai.river.pilot.kit.PullRequestTarget
import ai.river.pilot.kit.IrohDiagnostics
import ai.river.pilot.kit.IrohEndpoints
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.MobileCore
import ai.river.pilot.kit.MultiRelay
import ai.river.pilot.kit.NetworkFollower
import ai.river.pilot.kit.NetworkMonitor
import ai.river.pilot.kit.OkHttpApkDownloadClient
import ai.river.pilot.kit.OkHttpWebSocketOpener
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.PairingLinkProblem
import ai.river.pilot.kit.PendingRemovals
import ai.river.pilot.kit.PinnedRoute
import ai.river.pilot.kit.QuestionDrafts
import ai.river.pilot.kit.RequestSnoozes
import ai.river.pilot.kit.RelayError
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RelayTiming
import ai.river.pilot.kit.RelayTransport
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.SocketCheck
import ai.river.pilot.kit.SocketFreshness
import ai.river.pilot.kit.StopAllReport
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.TransportKeyFile
import ai.river.pilot.kit.UsageAnalytics
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.displayPairingName
import ai.river.pilot.kit.endpointAfter
import ai.river.pilot.kit.sameRiverPilotAs
import ai.river.pilot.kit.unpairOnce
import ai.river.pilot.ui.SettingsPage
import ai.river.pilot.ui.trimPictureCache
import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import java.io.File
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import uniffi.river_pilot_mobile_ffi.DeviceInfo
import uniffi.river_pilot_mobile_ffi.EndpointConfig
import uniffi.river_pilot_mobile_ffi.PhoneClient
import uniffi.river_pilot_mobile_ffi.Platform
import uniffi.river_pilot_mobile_ffi.newTransportSecret

enum class AppTab(
    @get:StringRes val titleResource: Int,
) {
    Threads(R.string.tab_threads),
    Docs(R.string.tab_docs),
    PullRequests(R.string.tab_pull_requests),
    Search(R.string.tab_search),
}

/** A page pushed on a tab's stack. */
sealed interface AppRoute {
    val host: String

    data class Thread(val key: ThreadKey) : AppRoute {
        override val host: String get() = key.host
    }

    data class Plan(override val host: String, val id: String, val owner: String = host) : AppRoute

    data class Brief(override val host: String, val id: String, val pages: List<DocRef> = listOf(DocRef(host, id))) : AppRoute {
        val ref = pages.firstOrNull { it.host == host && it.id == id } ?: DocRef(host, id)
        // The stack owns the body, never the saved-state Bundle or an unbounded cache.
        internal var lastRead: BriefDetail? = null
    }
}

enum class Appearance { System, Light, Dark }

enum class PaletteChoice(@get:StringRes val label: Int) {
    Default(R.string.palette_default),
    RiverPilot(R.string.palette_river_pilot),
    Sakura(R.string.palette_sakura),
    Clearwater(R.string.palette_clearwater),
    Genesis(R.string.palette_genesis),
}

internal val readingPercentRange = 85..130 step 5

/** The unpaired computer an Add a computer flow was opened for. */
data class PairingTarget(
    val hostId: String,
    val hostName: String?,
)

/** Decoded `direct_pair` reply from a proxying hub; redacts `link` from `toString()`. */
internal class DirectPairOffer(val link: String, val host: String) {
    override fun toString(): String = "DirectPairOffer(host=$host, link=<redacted>)"
}

/**
 * The one object the screens share: the store, the multi-computer relay pool, and the lifecycle
 * and network plumbing that drives them. Everything runs on the main thread; the client parses
 * frames and the store decodes payloads off it.
 */
class AppModel(
    private val application: Application,
    relayClient: RelayTransport? = null,
    /** How each River Pilot is reached; tests stand a protocol fake in for a route. */
    routes: ((RiverPilotAddress) -> DirectRoute)? = null,
    /** The phone's network changes; tests stand a fake in for `ConnectivityManager`. */
    private val network: NetworkMonitor = ConnectivityNetworkMonitor(application),
    /** How pairing links are read; tests stand a fake in when the native library is absent. */
    private val parseLink: (String) -> PairingLink = PairingLink::parse,
    /** How long after backgrounding before idle connections and Iroh endpoints pause. */
    private val backgroundPauseDelayMillis: Long = BACKGROUND_PAUSE_MILLIS,
    /** Reconnect and keepalive timing for direct relay connections; tests pass fast values. */
    private val timing: RelayTiming = RelayTiming(),
    /** Test hook invoked whenever an endpoint's transport key is scheduled for deletion. */
    private val onForgetTransportKey: ((String) -> Unit)? = null,
    /** GitHub Releases client factory for in-app updates; built lazily only when updates are enabled. */
    updateClient: (() -> ApkDownloadClient) = {
        OkHttpApkDownloadClient(userAgent = "river-pilot-android/${BuildConfig.VERSION_NAME}")
    },
    /** Platform APK verifier and PackageInstaller wrapper; tests inject a fake. */
    apkInstaller: ApkInstaller = AndroidApkInstaller(application),
    /** Whether in-app release updates are enabled (false on debug / dev-checkout builds). */
    updatesSupported: Boolean = !BuildConfig.DEBUG && BuildConfig.VERSION_NAME != "dev",
    /** Current app version code, injectable for update tests. */
    currentVersionCode: Int = BuildConfig.VERSION_CODE,
    /** Wall clock for update check throttling, injectable for deterministic tests. */
    updateNowMillis: () -> Long = System::currentTimeMillis,
    /** Wall clock for question snoozes, injectable for deterministic tests. */
    internal val snoozeNowMillis: () -> Long = System::currentTimeMillis,
    /** Whether eligible proxied computers automatically pair directly in the background. */
    private val autoDirectPair: Boolean = true,
    private val createUsage: (CoroutineScope) -> UsageSink? = { null },
) {
    internal var usage by mutableStateOf<UsageSink?>(null)
        private set
    private var opened = false
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val preferences = application.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)

    val store: ThreadStore
    internal val alerts = ThreadAlerts(application, this, scope)
    private val quietRoutes = routes ?: { address: RiverPilotAddress -> route(address, quiet = true) }

    internal suspend fun refreshAlerts() = alerts.refresh(
        fetch = { pair -> alerts.fetchOnce(pair, quietRoutes, timing) },
        release = { iroh.releaseAll() },
    )

    val dashboard = DashboardStore()
    val docs = DocsStore(preferences.getString("brief-marks", null)) { marks ->
        preferences.edit { putString("brief-marks", marks) }
    }
    val snoozes = RequestSnoozes(
        saved = preferences.getString("request-snoozes", null),
        save = { saved -> preferences.edit { putString("request-snoozes", saved) } },
        nowMillis = snoozeNowMillis,
    )
    // Capture the visible order at open. Refreshes can move a PR between sections while
    // the reader is open; the detail still resolves its status against the live dashboard.
    internal var prPages by mutableStateOf(emptyList<HostedPR>())
        private set
    private var currentPR by mutableStateOf<HostedPR?>(null)
    var selectedPR: HostedPR?
        get() = currentPR
        set(value) {
            prPages = emptyList()
            currentPR = value
        }

    internal fun openPR(row: HostedPR, pages: List<HostedPR>) {
        prPages = pages
        currentPR = row
    }

    internal fun pagePR(opened: HostedPR, index: Int) {
        if (currentPR == opened) currentPR = prPages.getOrNull(index) ?: return
    }

    // Confirmed actions live beyond the screen that submitted them.
    fun buildPlan(plan: PlanDetail, confirmed: PlanBuild) {
        scope.launch { docs.build(store, plan, confirmed) }
    }

    fun mergePR(confirmed: PullRequestTarget, method: MergeMethod) {
        scope.launch { dashboard.merge(confirmed, method, store) }
    }

    // Requested locale to installed speech tag; null means checked but not installed.
    internal val dictationSupport = mutableStateMapOf<String, String?>()
    val updates =
        AppUpdateController(
            preferences = preferences,
            cacheDir = File(application.cacheDir, AppUpdateController.CACHE_SUBDIR),
            scope = scope,
            clientFactory = updateClient,
            installer = apkInstaller,
            currentVersionCode = currentVersionCode,
            updatesSupported = updatesSupported,
            nowMillis = updateNowMillis,
        )
    private val pairingsStore = PairingPreferences(application)

    /** Every River Pilot computer this phone is directly paired with. */
    var pairings by mutableStateOf(pairingsStore.loadAll())
        private set

    /** The currently selected paired computer (or the most recently paired), or null until paired. */
    val pairing: DirectPairing?
        get() = pairings.firstOrNull { it.hostId == orderingHost } ?: pairings.lastOrNull()

    /** Pairing from a link now, or how the last attempt ended. */
    var pairingState by mutableStateOf<PairingState>(PairingState.Idle)
        private set

    /** Counts completed pairing attempts so pairing forms clear consumed links even on same-host re-pairing. */
    var pairingCompletions by mutableIntStateOf(0)
        private set

    /** Why a computer was removed, for the pairing screen or Settings to say. */
    var notice by mutableStateOf<String?>(null)
        private set

    /**
     * A pairing link another app opened River Pilot with, waiting for the user to
     * confirm it: a web page could open one that names someone else's River Pilot.
     */
    var offeredLink by mutableStateOf<PairingLink?>(null)

    /** Whether the app has at least one paired River Pilot computer. */
    val connects: Boolean get() = pairings.isNotEmpty()

    sealed interface PairingState {
        data object Idle : PairingState

        /**
         * Connecting to `name` to spend the code. `digits` are those this phone shows while the
         * computer asks its user to Allow it, beside the same six; null until it asks, and again
         * when the connection that showed them is gone.
         */
        data class Pairing(
            val name: String,
            val digits: String? = null,
        ) : PairingState

        data class Failed(
            val reason: String,
        ) : PairingState
    }

    /**
     * This phone's Iroh endpoints, one per River Pilot it is paired with or still removing itself from,
     * each started the first time that River Pilot is dialled, from the pairing's transport key (sealed
     * by a Keystore key of its own, in no-backup storage) and the device key.
     */
    private val iroh =
        IrohEndpoints(
            { slot ->
                TransportKeyFile(
                    File(application.noBackupFilesDir, "river-pilot-transport/$slot"),
                    KeystoreSecretWrap(application, "$TRANSPORT_WRAP-$slot"),
                ) {
                    newTransportSecret()
                }
            },
            { KeystoreDeviceKey.loadOrCreate(application) },
        ) { secret, signer -> PhoneClient(secret, signer, deviceInfo(), EndpointConfig(portMapping = true)) }

    /** The path of the latest Iroh connection (kept for backwards compatibility). */
    val irohPath: StateFlow<IrohPath?> get() = iroh.path

    /** The live Iroh path per endpoint ID, for multi-computer Advanced Settings. */
    val irohPaths: StateFlow<Map<String, IrohPath>> get() = iroh.paths

    /**
     * The River Pilot instances this phone forgot but could not tell yet: each is told on the next launch,
     * return to the front or network change, and only then is its transport key deleted.
     */
    private val removals =
        PendingRemovals(
            pairingsStore.removing,
            scope,
            unpair = { removing ->
                try {
                    unpairOnce(
                        removing,
                        quietRoutes,
                        Dispatchers.Default.limitedParallelism(1),
                        timing,
                    )
                } finally {
                    // Between tries its endpoint stops; its transport key stays.
                    removing.iroh?.let { address ->
                        if (
                            pairings.none { it.iroh?.endpointId == address.endpointId } &&
                                !endpointInUseByPairing(address.endpointId)
                        ) {
                            iroh.release(address.endpointId)
                        }
                    }
                }
            },
            removed = { done ->
                if (!isDirectlyPaired(done.hostId)) optOutAutoDirectPair(done.hostId)
                done.iroh?.endpointId?.let { forgetOrDeferTransportKey(it) }
            },
        )

    private val multiRelay: MultiRelay? =
        if (relayClient != null) {
            null
        } else {
            MultiRelay(
                url = UNPAIRED_URL,
                initialPairings = pairings,
                routes = routes ?: { address -> route(address) },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                irohIdle = { endpoint ->
                    if (!endpointInUseByPairing(endpoint)) iroh.release(endpoint)
                },
                timing = timing,
                onSlotEvent = { slotToken, hostId, event, _, snapshot ->
                    scope.launch { handleSlotEvent(slotToken, hostId, event, snapshot) }
                },
                onPairingEvent = { slotToken, attemptId, event, _, snapshot ->
                    scope.launch { handlePairingEvent(slotToken, attemptId, event, snapshot) }
                },
                slotDispatcherFactory = { Dispatchers.Default.limitedParallelism(1) },
            )
        }

    /** Per-paired-computer live connection state, last failure, and suspension flag. */
    val pairingStatuses: StateFlow<Map<String, PairingConnectionStatus>> =
        multiRelay?.slotStates ?: EMPTY_PAIRING_STATUSES

    /** Connection state of an in-flight pairing attempt, or null when idle. */
    val pairingConnection: StateFlow<ConnectionState?> =
        multiRelay?.pairingConnection ?: EMPTY_PAIRING_CONNECTION

    var directPairingHost by mutableStateOf<String?>(null)
        private set
    var directPairIsAutomatic by mutableStateOf(false)
        private set
    val directPairErrors = mutableStateMapOf<String, String>()
    private val directPairOptOut = preferences.getStringSet(DIRECT_PAIR_OPT_OUT, null).orEmpty().toMutableSet()
    private val autoDirectPairAttempted = HashSet<String>()
    private var directPairHubId: String? = null
    private var directPairAttemptId: Long? = null
    private var directPairJob: Job? = null
    private var directPairSeq = 0L

    /** How this build reaches a River Pilot at `address`; a `quiet` connection's path is not shown in Settings. */
    private fun route(
        address: RiverPilotAddress,
        quiet: Boolean = false,
    ): DirectRoute =
        when (address) {
            is RiverPilotAddress.Pinned -> {
                val pinned = PinnedRoute(address, OkHttpWebSocketOpener(certificatePin = address.pin)) { KeystoreDeviceKey.loadOrCreate(application) }
                if (quiet) {
                    pinned
                } else {
                    val fallbackEndpoint = pairings.firstOrNull { it.pinned == address || it.fallback == address }?.iroh?.endpointId
                    // On wss:// now, as before the move or after a fallback: Settings shows no Iroh path for that pairing.
                    object : DirectRoute by pinned {
                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ) = pinned.admit(request, claim, confirm).also { iroh.leftIroh(fallbackEndpoint) }
                    }
                }
            }
            is RiverPilotAddress.Iroh ->
                nativeProblem?.let { throw DirectRefusal(Direct.INCOMPATIBLE, "This build of River Pilot can’t connect over Iroh: $it.") }
                    ?: if (quiet) iroh.quietRoute(address) else iroh.route(address)
        }

    /** Why the native library did not load at start, if it did not. */
    private val nativeProblem: String? get() = (application as? RiverPilotApplication)?.nativeProblem

    /** What this phone tells the River Pilot about itself in every Iroh hello, for its devices list. */
    private fun deviceInfo() =
        DeviceInfo(
            platform = Platform.ANDROID,
            model = listOf(Build.MANUFACTURER.replaceFirstChar { it.uppercase() }, Build.MODEL).joinToString(" "),
            os = "Android ${Build.VERSION.RELEASE}",
            appVersion = BuildConfig.VERSION_NAME,
        )

    val drafts: QuestionDrafts
    private val paths = mutableStateMapOf<AppTab, List<AppRoute>>()
    var selectedTab by mutableStateOf(AppTab.Threads)
        private set
    val currentRoute: AppRoute? get() = paths[selectedTab]?.lastOrNull()
    val route: ThreadKey? get() = (currentRoute as? AppRoute.Thread)?.key
    var appearance by mutableStateOf(Appearance.entries.firstOrNull { it.name == preferences.getString("appearance", null) } ?: Appearance.System)
        private set

    fun chooseAppearance(value: Appearance) {
        if (appearance == value) return
        appearance = value
        usage?.track(UsageEvent.ThemeChanged(UsageEvent.ThemeSetting.Mode))
        preferences.edit { putString("appearance", value.name) }
    }

    var palette by mutableStateOf(PaletteChoice.entries.firstOrNull { it.name == preferences.getString("palette", null) } ?: PaletteChoice.Default)
        private set
    var pureBlack by mutableStateOf(preferences.getBoolean("pureBlack", false))
        private set
    var readingPercent by mutableIntStateOf(preferences.getInt("readingPercent", 100).takeIf { it in readingPercentRange } ?: 100)
        private set

    fun choosePalette(value: PaletteChoice) {
        if (palette == value) return
        palette = value
        usage?.track(UsageEvent.ThemeChanged(UsageEvent.ThemeSetting.Palette))
        preferences.edit { putString("palette", value.name) }
    }

    fun choosePureBlack(value: Boolean) {
        if (pureBlack == value) return
        pureBlack = value
        usage?.track(UsageEvent.ThemeChanged(UsageEvent.ThemeSetting.PureBlack))
        preferences.edit { putBoolean("pureBlack", value) }
    }

    fun chooseReadingPercent(value: Int) {
        require(value in readingPercentRange)
        readingPercent = value
        preferences.edit { putInt("readingPercent", value) }
    }

    var cacheClearJob by mutableStateOf<Job?>(null)
        private set
    var cacheClearFailed by mutableStateOf(false)
        private set

    // A confirmed clear must finish even if the row scrolls away or Settings closes.
    fun clearSavedCache() {
        if (cacheClearJob?.isActive == true) return
        cacheClearFailed = false
        cacheClearJob = scope.launch {
            try {
                store.clearSavedCache()
            } catch (problem: IOException) {
                store.error.value = problem.message
                cacheClearFailed = true
            }
        }
    }

    /** Settings covers every other screen, so opening a thread closes it. */
    internal var settingsEntry by mutableStateOf<SettingsPage?>(null)
    var showSettings: Boolean
        get() = settingsEntry != null
        set(value) { settingsEntry = if (value) SettingsPage.Overview else null }
    /** Whether the Add a computer pairing screen is shown (from Settings or an unpaired thread). */
    var showAddComputer by mutableStateOf(false)
        private set
    /** The unpaired computer an Add a computer flow was opened for, or null for a generic add. */
    var pairingTarget by mutableStateOf<PairingTarget?>(null)
        private set

    /**
     * Single entry point for pairing a specific unpaired host (e.g. from an unpaired thread).
     * Opens the Add a computer flow today while carrying the owning host's ID and display name
     * for future desktop-assisted pairing.
     */
    fun pairHost(
        hostId: String,
        hostName: String? = null,
    ) {
        val cleanName = hostName?.let(::displayPairingName)?.takeIf { it.isNotEmpty() }
        pairingTarget = PairingTarget(hostId, cleanName)
        showSettings = false
        showAddComputer = true
    }

    fun openAddComputer() {
        pairingTarget = null
        showAddComputer = true
    }

    fun closeAddComputer() {
        showAddComputer = false
        pairingTarget = null
    }
    var startupError by mutableStateOf<String?>(null)
        private set
    var orderingHost by mutableStateOf(preferences.getString(ORDERING_HOST, "").orEmpty())
        private set

    val isUnifiedSidebar: Boolean get() = ThreadGrouping.isAllHosts(orderingHost)

    fun knownComputerEntries(hosts: List<HostState>): List<HostState> {
        val byId = hosts.associateBy { it.id }
        return (hosts + pairings.filter { it.hostId !in byId }.map { HostState(it.hostId, it.hostName, online = false, lastSeen = 0L) }).sortedBy { it.id }
    }

    /** A sleeping desktop still sets the order. Connectivity only chooses where to send work. */
    fun unifiedOrderingHost(hosts: List<HostState> = store.hosts.value): String? =
        pairings.firstOrNull { p -> hosts.any { it.id == p.hostId && it.hasSidebarOrder } }?.hostId
            ?: preferredComputer(hosts)

    fun preferredComputer(hosts: List<HostState>): String? =
        pairings.firstOrNull { p -> hosts.any { it.id == p.hostId && it.online && it.snapshot != null } }?.hostId
            ?: pairings.firstOrNull { p -> hosts.any { it.id == p.hostId && it.snapshot != null } }?.hostId
            ?: hosts.firstOrNull { it.online && it.snapshot != null }?.id
            ?: hosts.firstOrNull { it.snapshot != null }?.id
            ?: pairings.firstOrNull()?.hostId

    /** The computer Docs and other single-host views show, following the user's selected host. */
    fun selectedHost(hosts: List<HostState> = store.hosts.value): HostState? {
        val order = pairings.withIndex().associate { (index, paired) -> paired.hostId to index }
        val sorted = hosts.sortedWith(compareBy({ order[it.id] ?: Int.MAX_VALUE }, { it.id }))
        if (!ThreadGrouping.isAllHosts(orderingHost)) {
            sorted.firstOrNull { it.id == orderingHost }?.let { return it }
            if (isDirectlyPaired(orderingHost)) return null
        }
        val preferred = preferredComputer(sorted)
        if (preferred != null) {
            sorted.firstOrNull { it.id == preferred && it.online }?.let { return it }
        }
        return sorted.firstOrNull { it.online } ?: sorted.firstOrNull()
    }

    private fun reconcileOrderingAfterRemoval(hostId: String, remaining: List<DirectPairing>) {
        if (orderingHost == hostId || (isUnifiedSidebar && remaining.size == 1)) {
            chooseOrderingHost(
                if (remaining.size > 1) ThreadGrouping.ALL_HOSTS
                else store.hosts.value.firstOrNull { it.online && it.id != hostId }?.id ?: remaining.firstOrNull()?.hostId.orEmpty(),
            )
        }
    }

    var collapsedWarps by mutableStateOf(preferences.getStringSet("collapsedWarps", null).orEmpty())
        private set

    fun toggleWarp(sectionId: String) {
        collapsedWarps = if (sectionId in collapsedWarps) collapsedWarps - sectionId else collapsedWarps + sectionId
        preferences.edit { putStringSet("collapsedWarps", collapsedWarps) }
    }

    var showRequestPill by mutableStateOf(preferences.getBoolean("showRequestPill", true))
        private set

    fun chooseRequestPill(show: Boolean) {
        showRequestPill = show
        preferences.edit { putBoolean("showRequestPill", show) }
    }

    var foldIdleThreads by mutableStateOf(preferences.getBoolean(FOLD_IDLE_THREADS, true))
        private set

    fun chooseFoldIdleThreads(fold: Boolean) {
        foldIdleThreads = fold
        preferences.edit { putBoolean(FOLD_IDLE_THREADS, fold) }
    }

    var importantThreads by mutableStateOf(ImportantThreads.decode(preferences.getString(IMPORTANT_THREADS, null)))
        private set

    fun isImportant(key: ThreadKey): Boolean = key in importantThreads

    fun toggleImportant(key: ThreadKey) {
        importantThreads = ImportantThreads.toggle(importantThreads, key)
        saveImportantThreads()
    }

    private fun forgetImportantHost(hostId: String) {
        val remaining = ImportantThreads.forgetHost(importantThreads, hostId)
        if (remaining != importantThreads) {
            importantThreads = remaining
            saveImportantThreads()
        }
    }

    private fun saveImportantThreads() {
        preferences.edit {
            if (importantThreads.isEmpty()) remove(IMPORTANT_THREADS)
            else putString(IMPORTANT_THREADS, ImportantThreads.encode(importantThreads))
        }
    }

    private var started = false
    internal var startupGrace by mutableStateOf(false)
        private set

    internal val awaitingFirstSidebar: Boolean
        get() = startupGrace && store.hosts.value.none {
            (isUnifiedSidebar || it.id == orderingHost) && (it.snapshot != null || it.error != null)
        }

    private var backgrounded = false
    private var pauseJob: Job? = null
    private var stopAllJob: Job? = null

    private val _stopAllBusy = MutableStateFlow(false)
    val stopAllBusy: StateFlow<Boolean> get() = _stopAllBusy

    private val _stopAllNotice = MutableStateFlow<String?>(null)
    val stopAllNotice: StateFlow<String?> get() = _stopAllNotice

    fun clearStopAllNotice(expected: String? = null) {
        if (expected == null) _stopAllNotice.value = null
        else _stopAllNotice.compareAndSet(expected, null)
    }

    /** Runs confirmed Stop All / Resume on [scope] so navigating away from the sidebar never cancels remaining computers. */
    fun runStopOrResumeAll(
        isStop: Boolean,
        targets: List<HostState>,
        perHostTimeoutMs: Long = ThreadStore.STOP_ALL_PER_HOST_TIMEOUT_MS,
    ) {
        if (targets.isEmpty() || _stopAllBusy.value) return
        val pairedNames = pairings.associate { it.hostId to it.hostName }
        val fallbackName = application.getString(R.string.sidebar_mac)
        val allLabel = application.getString(R.string.sidebar_all_computers)
        val targetLabel = if (targets.size == 1) cleanHostDisplayName(targets[0].name) ?: fallbackName else allLabel
        _stopAllBusy.value = true
        stopAllJob =
            scope.launch {
                val message =
                    try {
                        when {
                            isStop && targets.size == 1 ->
                                StopAllReport.stopped(store.stopAll(targets[0].id, perHostTimeoutMs), store.hosts.value, pairedNames)
                            isStop ->
                                store.stopAll(targets, perHostTimeoutMs).let { (ok, r) ->
                                    StopAllReport.stoppedAll(ok, r, store.hosts.value, pairedNames)
                                }
                            targets.size == 1 ->
                                StopAllReport.resumed(store.resumeAll(targets[0].id, perHostTimeoutMs), store.hosts.value, pairedNames)
                            else ->
                                store.resumeAll(targets, perHostTimeoutMs).let { (ok, r) ->
                                    StopAllReport.resumedAll(ok, r, store.hosts.value, pairedNames)
                                }
                        }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        val reason = ThreadStore.hostFailureReason(failure)
                        store.error.value = reason
                        application.getString(R.string.sidebar_unconfirmed, targetLabel, reason)
                    } finally {
                        _stopAllBusy.value = false
                    }
                _stopAllNotice.value = message
            }
    }

    /**
     * What each change of the phone's network does: a switch (another default network, the same
     * one back after a loss, or a VPN coming or going) replaces WebSockets with fresh ones and
     * leaves Iroh sessions as they are; every change reaches all running Iroh endpoints.
     */
    internal val networkChanges =
        NetworkFollower { store.networkSwitched() }.also {
            it.subscribeEndpoint { iroh.networkChange() }
            it.subscribe { removals.attempt() }
        }

    private val freshness = SocketFreshness(STALE_AFTER_MILLIS, REPLACED_RECENTLY_MILLIS)
    private val connectivity: ConnectivityManager? = application.getSystemService(ConnectivityManager::class.java)

    init {
        val client: RelayTransport = relayClient ?: checkNotNull(multiRelay)
        store =
            ThreadStore(
                client,
                scope,
                Dispatchers.Default,
                storageDirectory = File(application.noBackupFilesDir, "river-pilot-mobile"),
                isMetered = {
                    connectivity?.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED
                },
                io = Dispatchers.IO,
            )
        store.threadStarts.pairedDevice = { pairingFor(it)?.device }
        store.onHostSynced = { scheduleAutoDirectPair() }
        drafts = QuestionDrafts(store, scope)
        scope.launch { store.hosts.collect { snoozes.pruneResolved(it) } }
        scope.launch { snoozes.awaitAndPruneExpired() }
        multiRelay?.let { relay ->
            scope.launch {
                combine(relay.settledHostIds, store.cacheRestored) { keep, restored ->
                    keep.takeIf { restored }
                }.collect { keep ->
                    if (keep != null) {
                        store.pruneUnownedCachedHosts(keep)
                        if (!isUnifiedSidebar && orderingHost !in keep) {
                            chooseOrderingHost(
                                if (pairings.size > 1) ThreadGrouping.ALL_HOSTS
                                else store.hosts.value.firstOrNull { it.online && it.id in keep }?.id
                                    ?: keep.firstOrNull()
                                    ?: pairings.firstOrNull()?.hostId.orEmpty(),
                            )
                        }
                    }
                }
            }
        }
    }

    /** Live Iroh endpoint diagnostics for one paired computer in Storage & diagnostics. */
    fun endpointDiagnostics(hostId: String): IrohDiagnostics? {
        val ep = pairingFor(hostId)?.iroh?.endpointId ?: return null
        return iroh.diagnostics(ep)
    }

    /**
     * Support-safe summary of every paired computer's connection state: public IDs, paths, relays,
     * and last errors — never a key, pairing code, or signature.
     */
    fun diagnosticsReport(): String {
        val info = deviceInfo()
        val lines = mutableListOf("River Pilot for Android ${info.appVersion}, ${info.model}, ${info.os}")
        val statuses = pairingStatuses.value
        val pathsMap = irohPaths.value
        val fallbackConnection = store.connection.value
        if (pairings.isEmpty()) {
            lines += "Not paired"
        } else {
            for (paired in pairings) {
                lines += "Paired with: ${paired.hostName} (${paired.hostId})"
                paired.iroh?.let { ep ->
                    lines += "Computer id: ${ep.endpointId}"
                    lines += "Relays: ${if (ep.relays.isEmpty()) "none" else ep.relays.joinToString(", ")}"
                    lines += "Direct addresses: ${if (ep.addrs.isEmpty()) "none" else ep.addrs.joinToString(", ")}"
                    pathsMap[ep.endpointId]?.let { path ->
                        lines += "Path: ${path.kind.name.lowercase()} ${path.remote.orEmpty()}".trimEnd()
                    }
                    iroh.diagnostics(ep.endpointId)?.let { diag ->
                        lines += "Transport id: ${diag.transportId}"
                        lines += "Home relay: ${diag.homeRelay ?: "none"}"
                        diag.lastError?.let { lines += "Endpoint error: $it" }
                    }
                }
                paired.pinned?.let { pinned -> lines += "Older path: ${pinned.url}" }
                lines += "Iroh first: ${if (paired.address is RiverPilotAddress.Iroh) "yes" else "no"}"
                val state = statuses[paired.hostId]?.state ?: fallbackConnection
                lines +=
                    when (state) {
                        ConnectionState.Connecting -> "Connection: connecting"
                        ConnectionState.Open -> "Connection: connected"
                        is ConnectionState.Offline -> "Connection: offline, ${state.reason}"
                    }
                statuses[paired.hostId]?.lastFailure?.let { failure ->
                    lines += "Last failure: ${failure.reason}"
                }
            }
        }
        startupError?.let { lines += "Error: $it" }
        return lines.joinToString("\n")
    }

    fun isDirectlyPaired(hostId: String): Boolean = pairings.any { it.hostId == hostId }

    fun pairingFor(hostId: String): DirectPairing? = pairings.firstOrNull { it.hostId == hostId }

    fun canConnectDirectly(host: HostState): Boolean =
        !isDirectlyPaired(host.id) && host.online && multiRelay?.proxyHubFor(host.id) != null && host.snapshot?.capabilities?.directPair == true

    private fun optOutAutoDirectPair(hostId: String) {
        if (directPairOptOut.add(hostId)) preferences.edit { putStringSet(DIRECT_PAIR_OPT_OUT, HashSet(directPairOptOut)) }
    }

    private fun clearAutoDirectPairOptOut(hostId: String) {
        if (directPairOptOut.remove(hostId)) preferences.edit { putStringSet(DIRECT_PAIR_OPT_OUT, HashSet(directPairOptOut)) }
    }

    private fun hasPendingRemoval(hostId: String): Boolean =
        pairingsStore.removing.load().any { it.hostId == hostId }

    private fun canAutoDirectPair(host: HostState): Boolean =
        autoDirectPair &&
            !isDirectlyPaired(host.id) &&
            host.hasCurrentSnapshot &&
            host.snapshot?.capabilities?.directPair == true &&
            host.snapshot?.capabilities?.directPairRecoverable == true &&
            host.id !in directPairOptOut &&
            host.id !in autoDirectPairAttempted &&
            multiRelay?.proxyHubFor(host.id) != null &&
            !hasPendingRemoval(host.id)

    private fun scheduleAutoDirectPair() {
        if (!autoDirectPair || backgrounded || directPairingHost != null || pairingState is PairingState.Pairing) return
        val next = store.hosts.value.filter(::canAutoDirectPair).minByOrNull { it.id } ?: return
        connectDirectly(next.id, automatic = true)
    }

    /** Requests a key-bound `v=2` link from the proxying hub and feeds it into the existing pairing flow. */
    fun connectDirectly(targetHostId: String, automatic: Boolean = false, fromSettings: Boolean = false) {
        if (isDirectlyPaired(targetHostId)) { directPairErrors.remove(targetHostId); return }
        if (backgrounded || pairingState is PairingState.Pairing) return
        if (directPairingHost != null) {
            if (automatic || !directPairIsAutomatic) return
            if (directPairingHost == targetHostId) {
                pairingFromSettings = fromSettings
                directPairIsAutomatic = false
                directPairErrors.remove(targetHostId)
                return
            }
        }
        val relay = multiRelay
        val hubId = relay?.proxyHubFor(targetHostId) ?: return run {
            if (!automatic) directPairErrors[targetHostId] = "Not connected through a paired computer."
        }
        if (directPairingHost != null) cancelDirectPair(requeueAuto = true)
        val seq = ++directPairSeq
        if (!automatic) directPairErrors.remove(targetHostId)
        autoDirectPairAttempted.add(targetHostId)
        directPairingHost = targetHostId
        pairingFromSettings = fromSettings
        directPairIsAutomatic = automatic
        directPairHubId = hubId
        directPairJob = scope.launch {
            val parsed = try {
                val obj = withTimeout(timing.connectTimeout) { relay.callVia(hubId, targetHostId, "direct_pair", JsonObject(emptyMap())) } as? JsonObject
                fun field(key: String) = (obj?.get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content?.ifEmpty { null }
                val offer = DirectPairOffer(field("link") ?: error("Couldn’t read the direct pairing reply."), field("host") ?: error("Couldn’t read the direct pairing reply."))
                check(offer.host == targetHostId) { "Direct pairing reply was for another computer." }
                val decoded = try { parseLink(offer.link) } catch (p: PairingLinkProblem) { throw p } catch (_: Exception) { error("Invalid pairing link.") }
                val irohAddress = decoded.address as? RiverPilotAddress.Iroh
                check(irohAddress != null) { "Direct pairing requires an Iroh link." }
                check(decoded.host == targetHostId) { "Pairing link was for another computer." }
                check(pairings.none { it.hostId != targetHostId && it.iroh?.endpointId == irohAddress.endpointId }) { "Pairing link matches another paired computer." }
                decoded
            } catch (error: Exception) {
                if (error is CancellationException && error !is TimeoutCancellationException) {
                    if (directPairSeq == seq) clearDirectPairState()
                    throw error
                }
                val reason = when (error) {
                    is TimeoutCancellationException -> "Timed out connecting directly."
                    is RelayError.HostError -> error.hostMessage.ifBlank { "Couldn’t connect directly." }
                    is RelayError -> "Lost connection to the paired computer."
                    is PairingLinkProblem -> error.message?.ifBlank { null } ?: "Invalid pairing link."
                    is IllegalStateException -> error.message ?: "Couldn’t connect directly."
                    else -> "Couldn’t connect directly."
                }
                if (directPairSeq != seq) return@launch
                val wasAuto = directPairIsAutomatic
                clearDirectPairState()
                if (!wasAuto) directPairErrors[targetHostId] = reason
                scheduleAutoDirectPair()
                return@launch
            }
            if (directPairSeq != seq) return@launch
            if (backgrounded || pairingState is PairingState.Pairing) {
                if (directPairIsAutomatic) autoDirectPairAttempted.remove(targetHostId)
                clearDirectPairState()
                return@launch
            }
            if (isDirectlyPaired(targetHostId)) {
                clearDirectPairState()
                scheduleAutoDirectPair()
                return@launch
            }
            if (relay.proxyHubFor(targetHostId) != hubId) {
                val wasAuto = directPairIsAutomatic
                clearDirectPairState()
                if (!wasAuto) directPairErrors[targetHostId] = "Lost connection to the paired computer."
                scheduleAutoDirectPair()
                return@launch
            }
            pair(parsed, directTargetHostId = targetHostId)
        }
    }

    private fun clearDirectPairState() {
        directPairingHost = null
        directPairIsAutomatic = false
        directPairHubId = null
        directPairAttemptId = null
    }

    private fun cancelDirectPair(requeueAuto: Boolean = false) {
        directPairSeq += 1
        directPairJob?.cancel()
        directPairJob = null
        val cancelledHost = directPairingHost
        val wasAuto = directPairIsAutomatic
        val hadDirectAttempt = directPairAttemptId != null && directPairAttemptId == pairingAttempt
        clearDirectPairState()
        if (requeueAuto && wasAuto && cancelledHost != null) autoDirectPairAttempted.remove(cancelledHost)
        if (hadDirectAttempt) {
            val previousEndpoint = pendingPairingEndpoint
            pendingPairingEndpoint = null
            pairingAttempt += 1
            scope.launch {
                multiRelay?.cancelPairing()
                finishPairingEndpoint(previousEndpoint)
            }
        }
    }

    /**
     * A link another app opened River Pilot with: it pairs only once the user confirms it. Another app's
     * link arriving while a confirmation prompt is already showing is ignored, so a later intent
     * cannot replace what the user is reading or disturb the prompt with a malformed link.
     */
    fun offer(text: String) {
        if (offeredLink != null) return
        try {
            offeredLink = parseLink(text)
        } catch (problem: PairingLinkProblem) {
            notice = null
            pairingState = PairingState.Failed(problem.message.orEmpty())
        }
    }

    /**
     * The user confirmed `link`, the one the dialog showed. Another app may
     * have offered a different link since: that one is not paired.
     */
    fun acceptOfferedLink(link: PairingLink) {
        if (offeredLink != link) return
        offeredLink = null
        pair(link)
    }

    /** Pairs with the River Pilot a link the user scanned or pasted names. */
    fun pair(text: String) {
        try {
            pair(parseLink(text), fromSettings = showAddComputer && pairingTarget == null)
        } catch (problem: PairingLinkProblem) {
            notice = null
            pairingState = PairingState.Failed(problem.message.orEmpty())
        }
    }

    /**
     * Pairs with an additional (or re-paired) River Pilot computer without interrupting any
     * computers already connected.
     */
    internal fun pair(link: PairingLink, directTargetHostId: String? = null, fromSettings: Boolean = false) {
        if (directTargetHostId == null) {
            pairingFromSettings = fromSettings
            pauseJob?.cancel()
            pauseJob = null
            if (directPairIsAutomatic) directPairingHost?.let { autoDirectPairAttempted.remove(it) }
            directPairSeq += 1
            directPairJob?.cancel()
            directPairJob = null
            clearDirectPairState()
            // Each attempt shows only its own outcome: what an earlier notice said goes.
            notice = null
        } else if (backgrounded || pairingState is PairingState.Pairing) {
            if (directPairIsAutomatic) directPairingHost?.let { autoDirectPairAttempted.remove(it) }
            clearDirectPairState()
            return
        }
        val previousEndpoint = pendingPairingEndpoint
        val nextEndpoint = (link.address as? RiverPilotAddress.Iroh)?.endpointId
        pendingPairingEndpoint = nextEndpoint
        if (previousEndpoint != null && previousEndpoint != nextEndpoint) {
            finishPairingEndpoint(previousEndpoint)
        }
        val attempt = ++pairingAttempt
        if (directTargetHostId != null) directPairAttemptId = attempt
        else pairingState = PairingState.Pairing(link.displayName("River Pilot"))
        scope.launch {
            // Pairing a River Pilot this phone is still removing itself from: the new pairing wins.
            removals.clear { it.sameRiverPilotAs(link) }
            if (attempt != pairingAttempt) return@launch
            multiRelay?.startPairing(attempt, link, deviceName(), expectedHostId = directTargetHostId)
        }
    }

    /** Counts pairing attempts, so one the user replaced or cancelled never starts late. */
    private var pairingAttempt = 0L

    // Capture the origin when pairing starts: Settings may close before the welcome arrives.
    private var pairingFromSettings = false

    /** Iroh endpoint currently being dialed by an in-flight pairing attempt (must not be torn down). */
    @Volatile private var pendingPairingEndpoint: String? = null

    /** Endpoints whose transport-key deletion was deferred while a replacement pairing used them. */
    private val deferredForgottenEndpoints = HashSet<String>()

    /** Clears a pairing attempt's failure once the user has read it. */
    fun dismissPairingFailure() {
        if (pairingState is PairingState.Failed) pairingState = PairingState.Idle
    }

    /** Stops pairing from a link without affecting already-paired computers. */
    fun cancelPairing() {
        val wasAuto = directPairIsAutomatic
        if (wasAuto) directPairingHost?.let { autoDirectPairAttempted.remove(it) }
        directPairSeq += 1
        directPairJob?.cancel()
        directPairJob = null
        clearDirectPairState()
        val previousEndpoint = pendingPairingEndpoint
        pendingPairingEndpoint = null
        pairingAttempt += 1
        pairingState = PairingState.Idle
        scope.launch {
            multiRelay?.cancelPairing()
            finishPairingEndpoint(previousEndpoint)
        }
        if (!wasAuto) scheduleAutoDirectPair()
    }

    /** Forgets the currently selected paired computer (compatibility helper). */
    fun forget() {
        val target = pairing ?: return
        forget(target.hostId)
    }

    /**
     * Unpairs from one paired River Pilot computer: forgets it here at once, prunes its cached
     * host state, and tells it via [PendingRemovals]. Other paired computers stay connected.
     */
    fun forget(hostId: String) {
        val target = pairings.firstOrNull { it.hostId == hostId } ?: return
        optOutAutoDirectPair(hostId)
        directPairErrors.remove(hostId)
        if (hostId == directPairHubId || hostId == directPairingHost) cancelDirectPair(requeueAuto = hostId != directPairingHost)
        // Saved first: a phone that dies now still tells the River Pilot on its next launch.
        removals.mark(target)
        val remaining = pairings.filterNot { it.hostId == hostId }
        pairingsStore.saveAll(remaining)
        pairings = remaining
        alerts.forget(target)
        if (remaining.isEmpty()) {
            directPairErrors.clear()
            showSettings = false
            closeAddComputer()
        }
        scope.launch {
            multiRelay?.removePairing(hostId)
            stopUsing(target, remaining)
        }
        store.forgetHosts(setOf(hostId))
        docs.forget(hostId)
        snoozes.forget(hostId)
        forgetImportantHost(hostId)
        pruneRoutesFor(hostId)
        reconcileOrderingAfterRemoval(hostId, remaining)
        removals.attempt()
    }

    /** Unsuspends and reconnects one paired computer (or all computers when `hostId` is null). */
    fun reconnect(
        hostId: String? = null,
        fresh: Boolean = true,
    ) {
        pauseJob?.cancel()
        pauseJob = null
        val relay = multiRelay
        if (relay != null && hostId != null) {
            scope.launch { relay.reconnectHost(hostId, fresh) }
        } else {
            store.reconnectNow(fresh)
        }
    }

    private fun handlePairingEvent(
        slotToken: Long,
        attemptId: Long,
        event: DirectLink.Event,
        snapshot: DirectLink.Snapshot,
    ) {
        if (event is DirectLink.Event.Paired) {
            // Reconcile promotion independently of attemptId: MultiRelay promotes a welcomed
            // connection immediately, so if Cancel or another pairing attempt raced on Main,
            // any promoted slot must still be persisted and manageable (or otherwise ignored
            // if it was cancelled/superseded before promotion).
            val promotedLive = multiRelay?.currentSlotToken(event.pairing.hostId) == slotToken
            if (!promotedLive && attemptId != pairingAttempt) return
            val isCurrentAttempt = attemptId == pairingAttempt
            val isDirectPair = attemptId == directPairAttemptId
            val wasAuto = isDirectPair && directPairIsAutomatic
            val welcomedEndpoint = event.pairing.iroh?.endpointId
            if (welcomedEndpoint != null) deferredForgottenEndpoints.remove(welcomedEndpoint)
            directPairErrors.remove(event.pairing.hostId)
            if (!wasAuto) clearAutoDirectPairOptOut(event.pairing.hostId)
            upsertPairing(
                event.pairing,
                switchOrdering = isCurrentAttempt && (!pairingFromSettings || pairings.isEmpty()),
                isDirectPair = isDirectPair,
            )
            if (isCurrentAttempt) {
                usage?.track(UsageEvent.ComputerPaired(wasAuto))
                val previousEndpoint = pendingPairingEndpoint
                pendingPairingEndpoint = null
                if (previousEndpoint != welcomedEndpoint) finishPairingEndpoint(previousEndpoint)
                if (isDirectPair) clearDirectPairState()
                else { pairingCompletions += 1; pairingState = PairingState.Idle; notice = null }
                scheduleAutoDirectPair()
            }
            return
        }
        if (attemptId != pairingAttempt) return
        when (event) {
            is DirectLink.Event.Confirm -> {
                (pairingState as? PairingState.Pairing)?.let { attempt ->
                    pairingState = attempt.copy(digits = event.digits)
                }
            }
            is DirectLink.Event.PairingFailed -> {
                val previousEndpoint = pendingPairingEndpoint
                pendingPairingEndpoint = null
                if (attemptId == directPairAttemptId) {
                    val target = directPairingHost
                    val wasAuto = directPairIsAutomatic
                    if (event.code == Direct.CLOSE_NOT_PAIRED && target != null) optOutAutoDirectPair(target)
                    if (!wasAuto && target != null) directPairErrors[target] = event.reason
                    clearDirectPairState()
                } else pairingState = PairingState.Failed(event.reason)
                scope.launch {
                    multiRelay?.cancelPairing()
                    finishPairingEndpoint(previousEndpoint)
                }
                scheduleAutoDirectPair()
            }
            is DirectLink.Event.Updated -> {
                updateExistingPairing(slotToken, event.pairing, snapshot)
            }
            is DirectLink.Event.Removed -> {
                handleSlotEvent(slotToken, event.pairing.hostId, event, snapshot)
            }
            is DirectLink.Event.Suspended -> Unit
            is DirectLink.Event.Paired -> Unit
        }
    }

    private fun handleSlotEvent(
        slotToken: Long,
        hostId: String,
        event: DirectLink.Event,
        snapshot: DirectLink.Snapshot,
    ) {
        // Validate against the slot currently owning `hostId` so delayed callbacks from a replaced
        // or forgotten slot can never modify or remove a newer pairing (even with the same device ID).
        if (multiRelay?.currentSlotToken(hostId) != slotToken) return
        when (event) {
            is DirectLink.Event.Updated -> {
                updateExistingPairing(slotToken, event.pairing, snapshot)
            }
            is DirectLink.Event.Removed -> {
                val existing = pairings.firstOrNull { it.hostId == hostId } ?: return
                if (existing.device != event.pairing.device) return
                optOutAutoDirectPair(hostId)
                directPairErrors.remove(hostId)
                if (hostId == directPairHubId || hostId == directPairingHost) cancelDirectPair(requeueAuto = hostId != directPairingHost)
                val remaining = pairings.filterNot { it.hostId == hostId }
                pairingsStore.saveAll(remaining)
                pairings = remaining
                alerts.forget(existing)
                if (remaining.isEmpty()) {
                    directPairErrors.clear()
                    showSettings = false
                    closeAddComputer()
                }
                val endpoint = event.pairing.iroh?.endpointId
                scope.launch {
                    multiRelay?.removePairing(hostId, expectedToken = slotToken)
                    if (endpoint != null) forgetOrDeferTransportKey(endpoint)
                }
                store.forgetHosts(setOf(hostId))
                docs.forget(hostId)
                snoozes.forget(hostId)
                forgetImportantHost(hostId)
                pruneRoutesFor(hostId)
                reconcileOrderingAfterRemoval(hostId, remaining)
                notice =
                    if (event.keyReset) {
                        "${event.pairing.hostName} reset its connection key. Pair again to reconnect."
                    } else {
                        "${event.pairing.hostName} removed this phone. Pair again to reconnect."
                    }
            }
            is DirectLink.Event.Suspended -> Unit
            is DirectLink.Event.Paired,
            is DirectLink.Event.PairingFailed,
            is DirectLink.Event.Confirm -> Unit
        }
    }

    /**
     * Applies an address/name update only if the originating slot still owns `hostId` and the
     * exact same `(hostId, device)` pairing is active. Never resurrects a forgotten pairing or
     * drops a removal mark.
     */
    private fun updateExistingPairing(
        slotToken: Long,
        updated: DirectPairing,
        snapshot: DirectLink.Snapshot,
    ) {
        if (multiRelay?.currentSlotToken(updated.hostId) != slotToken) return
        if (snapshot.settled?.sameIdentityAs(updated) != true) return
        val existing = pairings.firstOrNull { it.hostId == updated.hostId && it.device == updated.device } ?: return
        if (existing == updated) return
        val next = pairings.map { if (it.hostId == updated.hostId && it.device == updated.device) updated else it }
        pairingsStore.saveAll(next)
        pairings = next
        stopUsing(existing, next)
    }

    /** Inserts or replaces `welcomed` in [pairings], preserving all other paired computers. */
    private fun upsertPairing(
        welcomed: DirectPairing,
        switchOrdering: Boolean,
        isDirectPair: Boolean = false,
    ) {
        removals.drop { it.sameRiverPilotAs(welcomed) }
        val previousSize = pairings.size
        val previousOnly = pairings.singleOrNull()?.hostId
        val replaced = pairings.firstOrNull { it.hostId == welcomed.hostId }
        val next =
            if (replaced != null) {
                pairings.map { if (it.hostId == welcomed.hostId) welcomed else it }
            } else {
                pairings + welcomed
            }
        if (next != pairings) {
            pairingsStore.saveAll(next)
            pairings = next
            if (replaced != null) alerts.forget(replaced) else alerts.reconcile()
            replaced?.let { before ->
                if (before != welcomed) stopUsing(before, next)
            }
        }
        if (!switchOrdering) return
        if (isDirectPair) {
            val isExplicitFilter =
                !isUnifiedSidebar &&
                    (orderingHost == welcomed.hostId ||
                        (orderingHost != previousOnly && store.host(orderingHost) != null))
            if (replaced == null && previousSize == 1 && !isExplicitFilter && orderingHost != ThreadGrouping.ALL_HOSTS) {
                chooseOrderingHost(ThreadGrouping.ALL_HOSTS)
            }
        } else {
            val keepExplicitFilter = !isUnifiedSidebar && (previousSize > 1 || orderingHost == welcomed.hostId) && next.any { it.hostId == orderingHost }
            if (replaced == null && next.size > 1) {
                if (!keepExplicitFilter) chooseOrderingHost(ThreadGrouping.ALL_HOSTS)
            } else if ((!isUnifiedSidebar || next.size == 1) && orderingHost != welcomed.hostId) {
                chooseOrderingHost(welcomed.hostId)
            }
        }
    }

    private fun pruneRoutesFor(hostId: String) {
        if (selectedPR?.hostId == hostId || selectedPR?.threadKey?.host == hostId) selectedPR = null
        else prPages = prPages.filterNot { it.hostId == hostId || it.threadKey.host == hostId }
        dashboard.forget(hostId)
        for (tab in paths.keys.toList()) {
            paths[tab] = paths[tab].orEmpty().mapNotNull { route ->
                when {
                    route.host == hostId -> null
                    route is AppRoute.Brief && route.pages.any { it.host == hostId } ->
                        route.copy(pages = route.pages.filterNot { it.host == hostId }).also { it.lastRead = route.lastRead }
                    else -> route
                }
            }
        }
    }

    /** Stops or forgets `before`'s Iroh endpoint once no remaining pairing uses it. */
    private fun stopUsing(
        before: DirectPairing,
        remaining: List<DirectPairing>,
    ) {
        val endpoint = before.iroh?.endpointId ?: return
        val stillUsed = remaining.firstOrNull { it.iroh?.endpointId == endpoint }
        val (_, fate) =
            endpointAfter(before, stillUsed) { id ->
                pairingsStore.removing.load().any { it.iroh?.endpointId == id }
            } ?: return
        if (endpointInUseByPairing(endpoint)) {
            if (fate == EndpointFate.Forgotten) deferredForgottenEndpoints.add(endpoint)
            return
        }
        when (fate) {
            EndpointFate.Released -> iroh.release(endpoint)
            EndpointFate.Forgotten -> forgetOrDeferTransportKey(endpoint)
        }
    }

    private fun endpointInUseByPairing(endpointId: String): Boolean =
        endpointId == pendingPairingEndpoint ||
            (multiRelay?.ownsEndpoint(endpointId) == true)

    private fun forgetOrDeferTransportKey(endpointId: String) {
        if (endpointInUseByPairing(endpointId)) {
            deferredForgottenEndpoints.add(endpointId)
            return
        }
        if (pairings.any { it.iroh?.endpointId == endpointId }) return
        if (pairingsStore.removing.load().any { it.iroh?.endpointId == endpointId }) return
        deferredForgottenEndpoints.remove(endpointId)
        forgetTransportKey(endpointId)
    }

    private fun finishPairingEndpoint(endpointId: String?) {
        if (endpointId == null) return
        if (deferredForgottenEndpoints.remove(endpointId)) {
            forgetOrDeferTransportKey(endpointId)
        } else if (!endpointInUseByPairing(endpointId)) {
            iroh.release(endpointId)
        }
    }

    /**
     * Shuts the Iroh endpoint for `endpointId` down and deletes its transport key and the Keystore key that
     * sealed it, off the main thread; the device key stays. A key that could not be deleted
     * grants nothing on its own: every connection also needs the device key's signature.
     */
    private fun forgetTransportKey(endpointId: String) {
        if (pairings.any { it.iroh?.endpointId == endpointId }) return
        onForgetTransportKey?.invoke(endpointId)
        scope.launch(Dispatchers.IO) { runCatching { iroh.forget(endpointId) } }
    }

    private fun deviceName(): String =
        Settings.Global.getString(application.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: listOf(Build.MANUFACTURER.replaceFirstChar { it.uppercase() }, Build.MODEL).joinToString(" ")

    private var lifecycleObserver: DefaultLifecycleObserver? = null

    fun start() {
        if (started) return
        started = true
        alerts.foreground()
        store.start()
        // The socket can open before either the saved sidebar or the host list arrives.
        // Allow the same grace period as the header, once per launch, not per reconnect.
        if (connects) {
            startupGrace = true
            scope.launch {
                delay(ConnectionNotice.OUTAGE_DELAY_MILLIS)
                startupGrace = false
            }
        }
        updates.start()
        // The app's launch: one try at each River Pilot still being told it was forgotten.
        removals.attempt()
        val observer =
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = foregrounded()

                override fun onStop(owner: LifecycleOwner) = backgrounded()
            }
        lifecycleObserver = observer
        ProcessLifecycleOwner.get().lifecycle.addObserver(observer)
        network.start { change ->
            scope.launch {
                val allSuspended =
                    pairings.isNotEmpty() &&
                        pairingState !is PairingState.Pairing &&
                        directPairingHost == null &&
                        pairings.all { pairingStatuses.value[it.hostId]?.suspended == true }
                networkChanges.changed(change, allSuspended)
            }
        }
    }

    /**
     * Records backgrounding and, after a short grace period, pauses idle computer connections and
     * releases their Iroh endpoints so multiple computers do not spin against Android's
     * `APP_BACKGROUND` firewall. Active pairing attempts awaiting confirmation are left running.
     */
    internal fun backgrounded() {
        if (!backgrounded) usage?.backgrounded()
        backgrounded = true
        alerts.background()
        cancelDirectPair(requeueAuto = true)
        freshness.backgrounded(SystemClock.elapsedRealtime())
        updates.onBackgrounded()
        store.flushCache()
        val relay = multiRelay ?: return
        pauseJob?.cancel()
        pauseJob =
            scope.launch {
                delay(backgroundPauseDelayMillis)
                if (pairingState is PairingState.Pairing) return@launch
                if (relay.pause()) {
                    iroh.releaseAll(keep = relay.activePairingEndpoints())
                    alerts.paused()
                }
            }
    }

    /**
     * After more than a moment in the background connections are resumed/replaced rather than
     * trusted: the store then shows connecting and loads every host again. A short absence only
     * probes and resyncs.
     */
    internal fun foregrounded() {
        // A cold alert refresh shares this model but never starts the process observer.
        if (!opened) {
            opened = true
            usage = createUsage(scope)
            store.usage = usage
            usage?.track(UsageEvent.AppOpened)
        } else if (backgrounded) {
            usage?.track(UsageEvent.AppForegrounded)
        }
        // An offline language may have been installed while the app was in the background.
        if (backgrounded) dictationSupport.filterValues { it == null }.keys.forEach(dictationSupport::remove)
        backgrounded = false
        snoozes.recheck()
        alerts.foreground()
        pauseJob?.cancel()
        pauseJob = null
        networkChanges.foregrounded()
        removals.attempt()
        updates.onForegrounded()
        val relay = multiRelay
        when (freshness.foregrounded(SystemClock.elapsedRealtime())) {
            SocketCheck.Replace -> {
                if (relay != null) scope.launch { relay.resume(fresh = true); scheduleAutoDirectPair() }
                else { store.reconnectNow(fresh = true); scheduleAutoDirectPair() }
            }
            SocketCheck.ProbeAndResync -> {
                if (relay != null) scope.launch { relay.resume(fresh = false); scheduleAutoDirectPair() }
                else { store.reconnectNow(); scheduleAutoDirectPair() }
                if (store.connection.value == ConnectionState.Open) store.resync()
            }
            SocketCheck.ProbeAndSettle -> {
                if (relay != null) scope.launch { relay.resume(fresh = false); scheduleAutoDirectPair() }
                else { store.reconnectNow(); scheduleAutoDirectPair() }
                store.resyncSettled()
            }
        }
    }

    internal fun saveNavigation() = Bundle().apply {
        putString("tab", selectedTab.name)
        putBoolean("settings", showSettings)
        settingsEntry?.let { putString("settingsEntry", it.name) }
        putBoolean("addComputer", showAddComputer)
        pairingTarget?.let { target ->
            putString("pairingTargetHostId", target.hostId)
            target.hostName?.let { putString("pairingTargetHostName", it) }
        }
        for ((tab, stack) in paths) {
            putStringArrayList("owners_${tab.name}", ArrayList(stack.map {
                when (it) {
                    is AppRoute.Plan -> it.owner
                    is AppRoute.Brief -> it.ref.owner
                    is AppRoute.Thread -> it.host
                }
            }))
            putStringArrayList(
                "routes_${tab.name}",
                ArrayList(
                    stack.flatMap { entry ->
                        when (entry) {
                            is AppRoute.Thread -> listOf("thread", entry.key.host, entry.key.thread)
                            is AppRoute.Plan -> listOf("plan", entry.host, entry.id)
                            is AppRoute.Brief -> listOf("brief", entry.host, entry.id)
                        }
                    }
                ),
            )
        }
    }

    internal fun restoreNavigation(state: Bundle) {
        // Activity recreation retains the application model. Keep the open reader and
        // its frozen page order without parceling document bodies or an entire library.
        val retained = paths.toMap()
        paths.clear()
        for (tab in AppTab.entries) {
            val typed = state.getStringArrayList("routes_${tab.name}")
            if (typed != null) {
                val owners = state.getStringArrayList("owners_${tab.name}")
                paths[tab] =
                    typed.chunked(3).mapIndexedNotNull { index, parts ->
                        val kind = parts.getOrNull(0) ?: return@mapIndexedNotNull null
                        val host = parts.getOrNull(1) ?: return@mapIndexedNotNull null
                        val id = parts.getOrNull(2) ?: return@mapIndexedNotNull null
                        val owner = owners?.getOrNull(index) ?: host
                        when (kind) {
                            "thread" -> AppRoute.Thread(ThreadKey(host, id))
                            "plan" -> AppRoute.Plan(host, id, owner)
                            "brief" -> {
                                val ref = DocRef(host, id, owner)
                                (retained[tab]?.getOrNull(index) as? AppRoute.Brief)?.takeIf { it.ref == ref }
                                    ?: AppRoute.Brief(host, id, listOf(ref))
                            }
                            else -> null
                        }
                    }
            } else {
                val keys = state.getStringArrayList(tab.name).orEmpty()
                paths[tab] =
                    keys.chunked(2).mapNotNull { pair ->
                        pair.getOrNull(1)?.let { AppRoute.Thread(ThreadKey(pair.first(), it)) }
                    }
            }
        }
        selectedTab = AppTab.entries.firstOrNull { it.name == state.getString("tab") } ?: AppTab.Threads
        settingsEntry = if (state.getBoolean("settings")) {
            SettingsPage.entries.firstOrNull { it.name == state.getString("settingsEntry") }?.destination
                ?: SettingsPage.Overview
        } else null
        showAddComputer = state.getBoolean("addComputer")
        pairingTarget =
            if (showAddComputer) {
                state.getString("pairingTargetHostId")?.let { id ->
                    PairingTarget(id, state.getString("pairingTargetHostName"))
                }
            } else {
                null
            }
    }

    internal fun retains(route: AppRoute) = paths.values.any { route in it }

    internal fun retains(key: ThreadKey) = retains(AppRoute.Thread(key))

    // Kept beside the store's outbox, under the same client address, so the two stay one set.
    internal val messageDrafts = MessageDrafts(File(application.noBackupFilesDir, "river-pilot-drafts"), relayClient?.url ?: UNPAIRED_URL, scope)

    internal val recoveredDrafts get() = messageDrafts.recoveredDrafts

    init {
        scope.launch {
            store.confirmedQueues.collect { confirmed ->
                messageDrafts.updatePresence(confirmed::threadExists, confirmed::contains)
            }
        }
    }

    internal fun messageDraft(key: ThreadKey?, queuedMessage: String? = null) = messageDrafts.editor(key, queuedMessage)

    /**
     * Whether this device holds any unsent outbox message or local composer/queued-edit draft for
     * any thread in [keys], matching desktop's guard before retiring a thread (`App.tsx`). Retries
     * outbox loading if startup restore failed, propagating I/O failures so Retire never proceeds
     * without confirming saved outbox state.
     */
    internal suspend fun hasUnsentWork(keys: Collection<ThreadKey>): Boolean {
        store.ensureOutboxLoaded()
        val pending = store.pending.value
        for (key in keys) {
            if (pending[key].orEmpty().isNotEmpty()) return true
            if (drafts.hasDraft(key)) return true
            val queuedIds =
                store.host(key.host)?.snapshot?.queued.orEmpty()
                    .filter { it.threadId == key.thread }
                    .map { it.id }
            if (messageDrafts.hasUnsentDraft(key, queuedIds)) return true
        }
        return false
    }

    /** A sidebar selection replaces the detail pane. Links inside that pane still push. */
    internal fun selectThread(key: ThreadKey) {
        paths[selectedTab] = listOf(AppRoute.Thread(key))
    }

    fun open(key: ThreadKey) {
        openRoute(AppRoute.Thread(key))
    }

    fun openPlan(hostId: String, id: String, owner: String = hostId) {
        openRoute(AppRoute.Plan(hostId, id, owner))
    }

    fun openBrief(hostId: String, id: String, pages: List<DocRef> = listOf(DocRef(hostId, id))) {
        openRoute(AppRoute.Brief(hostId, id, pages))
    }

    /** Replace the reader so Back returns to the grid, not every previously read page. */
    internal fun pageBrief(route: AppRoute.Brief, index: Int) {
        val next = route.pages.getOrNull(index) ?: return
        if (currentRoute != route) return
        paths[selectedTab] = paths[selectedTab].orEmpty().dropLast(1) + route.copy(host = next.host, id = next.id)
    }

    private fun openRoute(destination: AppRoute) {
        if (currentRoute != destination) paths[selectedTab] = paths[selectedTab].orEmpty() + destination
        selectedPR = null
        showSettings = false
        closeAddComputer()
    }

    fun back() {
        paths[selectedTab] = paths[selectedTab].orEmpty().dropLast(1)
    }

    fun select(tab: AppTab) {
        if (selectedTab == tab) paths.remove(tab)
        selectedTab = tab
    }

    /** The Threads list owns move progress and Undo, even for a chat opened from another tab. */
    internal fun showThreadListAfterMove() {
        if (selectedTab != AppTab.Threads) back()
        paths.remove(AppTab.Threads)
        selectedTab = AppTab.Threads
    }

    fun chooseOrderingHost(id: String) {
        if (orderingHost != id) startupGrace = false
        orderingHost = id
        preferences.edit { putString(ORDERING_HOST, id) }
        // Switching to a directly paired computer that is offline or suspended kicks a reconnect right away.
        val relay = multiRelay ?: return
        val targets = if (ThreadGrouping.isAllHosts(id)) pairings.map { it.hostId } else listOf(id).filter(::isDirectlyPaired)
        for (target in targets) {
            val status = relay.slotStates.value[target]
            if (status != null && (status.suspended || status.state is ConnectionState.Offline)) {
                reconnect(target, fresh = true)
            }
        }
    }

    /** Tears down background coroutines and relay slots cleanly (for test cleanup). */
    internal suspend fun close() {
        directPairSeq += 1
        directPairJob?.cancel()
        directPairJob = null
        clearDirectPairState()
        pauseJob?.cancel()
        pauseJob = null
        stopAllJob?.cancel()
        stopAllJob = null
        lifecycleObserver?.let {
            ProcessLifecycleOwner.get().lifecycle.removeObserver(it)
            lifecycleObserver = null
        }
        network.stop()
        updates.close()
        multiRelay?.close()
        scope.cancel()
    }

    private companion object {
        const val UNPAIRED_URL = "wss://river-pilot.invalid/client"
        const val ORDERING_HOST = "sidebarOrderingHost"
        const val FOLD_IDLE_THREADS = "foldIdleThreads"
        const val IMPORTANT_THREADS = "importantThreads"
        const val DIRECT_PAIR_OPT_OUT = "directPairOptOut"
        const val STALE_AFTER_MILLIS = 5_000L
        const val REPLACED_RECENTLY_MILLIS = 30_000L
        const val BACKGROUND_PAUSE_MILLIS = 15_000L

        /** The Keystore alias prefix of the keys that seal each pairing's transport key. */
        const val TRANSPORT_WRAP = "river-pilot-transport-wrap"

        val EMPTY_PAIRING_STATUSES: StateFlow<Map<String, PairingConnectionStatus>> = MutableStateFlow(emptyMap())
        val EMPTY_PAIRING_CONNECTION: StateFlow<ConnectionState?> = MutableStateFlow(null)
    }
}

class RiverPilotApplication : Application() {
    // Share endpoint ownership, but only the activity starts the live store and its outbox.
    private val shared = lazy {
        AppModel(this, createUsage = { scope ->
            if (BuildConfig.USAGE_TOKEN.isEmpty()) null
            else UsageAnalytics.create(scope, BuildConfig.USAGE_TOKEN, BuildConfig.VERSION_NAME) { noBackupFilesDir }
        })
    }
    internal val refreshModel: AppModel get() = modelOverride ?: shared.value
    private val lazyModel = lazy { shared.value.also { it.start() } }
    internal var modelOverride: AppModel? = null
    val model: AppModel get() = modelOverride ?: lazyModel.value

    /** Returns the live model without instantiating one on a cold BroadcastReceiver wakeup. */
    internal fun initializedModelOrNull(): AppModel? =
        modelOverride ?: if (lazyModel.isInitialized()) lazyModel.value else null

    /** Why the native library did not load at start, if it did not: Iroh is then unavailable. */
    var nativeProblem: String? = null
        private set

    override fun onCreate() {
        super.onCreate()
        // Before any Iroh endpoint is built: the native library's DNS resolver reads the
        // phone's DNS servers through this context.
        nativeProblem =
            try {
                MobileCore.installAndroidContext(this)
                null
            } catch (missing: LinkageError) {
                // UnsatisfiedLinkError the first time; NoClassDefFoundError after, in one process.
                "its native library is missing (${missing.javaClass.simpleName})"
            }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        trimPictureCache(level)
    }
}
