package ai.river.pilot

import ai.river.pilot.kit.ApkDownloadClient
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardStore
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectLink
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.EndpointFate
import ai.river.pilot.kit.HostState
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
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.displayPairingName
import ai.river.pilot.kit.endpointAfter
import ai.river.pilot.kit.sameRiverPilotAs
import ai.river.pilot.kit.unpairOnce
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
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import uniffi.river_pilot_mobile_ffi.DeviceInfo
import uniffi.river_pilot_mobile_ffi.EndpointConfig
import uniffi.river_pilot_mobile_ffi.PhoneClient
import uniffi.river_pilot_mobile_ffi.Platform
import uniffi.river_pilot_mobile_ffi.newTransportSecret

enum class AppTab(
    @get:StringRes val titleResource: Int,
) {
    Threads(R.string.tab_threads),
    PullRequests(R.string.tab_pull_requests),
    Search(R.string.tab_search),
}

enum class Appearance { System, Light, Dark }

/** The unpaired computer an Add a computer flow was opened for. */
data class PairingTarget(
    val hostId: String,
    val hostName: String?,
)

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
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val preferences = application.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)

    val store: ThreadStore
    val dashboard = DashboardStore()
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
                        routes ?: { address -> route(address, quiet = true) },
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
            removed = { done -> done.iroh?.endpointId?.let { forgetOrDeferTransportKey(it) } },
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
            )
        }

    /** Per-paired-computer live connection state, last failure, and suspension flag. */
    val pairingStatuses: StateFlow<Map<String, PairingConnectionStatus>> =
        multiRelay?.slotStates ?: EMPTY_PAIRING_STATUSES

    /** Connection state of an in-flight pairing attempt, or null when idle. */
    val pairingConnection: StateFlow<ConnectionState?> =
        multiRelay?.pairingConnection ?: EMPTY_PAIRING_CONNECTION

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
    private val paths = mutableStateMapOf<AppTab, List<ThreadKey>>()
    var selectedTab by mutableStateOf(AppTab.Threads)
        private set
    val route: ThreadKey? get() = paths[selectedTab]?.lastOrNull()
    var appearance by mutableStateOf(Appearance.entries.firstOrNull { it.name == preferences.getString("appearance", null) } ?: Appearance.System)
        private set

    fun chooseAppearance(value: Appearance) {
        appearance = value
        preferences.edit { putString("appearance", value.name) }
    }

    /** Settings covers every other screen, so opening a thread closes it. */
    var showSettings by mutableStateOf(false)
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

    fun unifiedOrderingHost(hosts: List<HostState> = store.hosts.value): String? =
        pairings.firstOrNull { p -> hosts.any { it.id == p.hostId && it.online && it.snapshot != null } }?.hostId
            ?: pairings.firstOrNull { p -> hosts.any { it.id == p.hostId && it.snapshot != null } }?.hostId
            ?: hosts.firstOrNull { it.online && it.snapshot != null }?.id
            ?: hosts.firstOrNull { it.snapshot != null }?.id
            ?: pairings.firstOrNull()?.hostId

    private fun reconcileOrderingAfterRemoval(hostId: String, remaining: List<DirectPairing>) {
        if (orderingHost == hostId || (isUnifiedSidebar && remaining.size == 1)) {
            chooseOrderingHost(
                if (remaining.size > 1) ThreadGrouping.ALL_HOSTS
                else store.hosts.value.firstOrNull { it.online && it.id != hostId }?.id ?: remaining.firstOrNull()?.hostId.orEmpty(),
            )
        }
    }

    var sidebarNeedsYou by mutableStateOf(preferences.getBoolean("sidebarNeedsYou", false))
        private set

    fun filterSidebar(needsYou: Boolean) {
        sidebarNeedsYou = needsYou
        preferences.edit { putBoolean("sidebarNeedsYou", needsYou) }
    }

    private var started = false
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
            )
        drafts = QuestionDrafts(store, scope)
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

    /** Live Iroh endpoint diagnostics for one paired computer, for Advanced Settings. */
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
            pair(parseLink(text))
        } catch (problem: PairingLinkProblem) {
            notice = null
            pairingState = PairingState.Failed(problem.message.orEmpty())
        }
    }

    /**
     * Pairs with an additional (or re-paired) River Pilot computer without interrupting any
     * computers already connected.
     */
    internal fun pair(link: PairingLink) {
        pauseJob?.cancel()
        pauseJob = null
        // Each attempt shows only its own outcome: what an earlier notice said goes.
        notice = null
        val previousEndpoint = pendingPairingEndpoint
        val nextEndpoint = (link.address as? RiverPilotAddress.Iroh)?.endpointId
        pendingPairingEndpoint = nextEndpoint
        if (previousEndpoint != null && previousEndpoint != nextEndpoint) {
            finishPairingEndpoint(previousEndpoint)
        }
        pairingState = PairingState.Pairing(link.displayName("River Pilot"))
        val attempt = ++pairingAttempt
        scope.launch {
            // Pairing a River Pilot this phone is still removing itself from: the new pairing wins.
            removals.clear { it.sameRiverPilotAs(link) }
            if (attempt != pairingAttempt) return@launch
            multiRelay?.startPairing(attempt, link, deviceName())
        }
    }

    /** Counts pairing attempts, so one the user replaced or cancelled never starts late. */
    private var pairingAttempt = 0L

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
        val previousEndpoint = pendingPairingEndpoint
        pendingPairingEndpoint = null
        pairingAttempt += 1
        pairingState = PairingState.Idle
        scope.launch {
            multiRelay?.cancelPairing()
            finishPairingEndpoint(previousEndpoint)
        }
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
        // Saved first: a phone that dies now still tells the River Pilot on its next launch.
        removals.mark(target)
        val remaining = pairings.filterNot { it.hostId == hostId }
        pairingsStore.saveAll(remaining)
        pairings = remaining
        if (remaining.isEmpty()) {
            showSettings = false
            closeAddComputer()
        }
        scope.launch {
            multiRelay?.removePairing(hostId)
            stopUsing(target, remaining)
        }
        store.forgetHosts(setOf(hostId))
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
            val welcomedEndpoint = event.pairing.iroh?.endpointId
            if (welcomedEndpoint != null) deferredForgottenEndpoints.remove(welcomedEndpoint)
            upsertPairing(event.pairing, switchOrdering = isCurrentAttempt)
            if (isCurrentAttempt) {
                val previousEndpoint = pendingPairingEndpoint
                pendingPairingEndpoint = null
                if (previousEndpoint != welcomedEndpoint) finishPairingEndpoint(previousEndpoint)
                pairingCompletions += 1
                pairingState = PairingState.Idle
                notice = null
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
                pairingState = PairingState.Failed(event.reason)
                scope.launch {
                    multiRelay?.cancelPairing()
                    finishPairingEndpoint(previousEndpoint)
                }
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
                val remaining = pairings.filterNot { it.hostId == hostId }
                pairingsStore.saveAll(remaining)
                pairings = remaining
                if (remaining.isEmpty()) {
                    showSettings = false
                    closeAddComputer()
                }
                val endpoint = event.pairing.iroh?.endpointId
                scope.launch {
                    multiRelay?.removePairing(hostId, expectedToken = slotToken)
                    if (endpoint != null) forgetOrDeferTransportKey(endpoint)
                }
                store.forgetHosts(setOf(hostId))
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
    ) {
        removals.drop { it.sameRiverPilotAs(welcomed) }
        val previousSize = pairings.size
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
            replaced?.let { before ->
                if (before != welcomed) stopUsing(before, next)
            }
        }
        if (switchOrdering) {
            val keepExplicitFilter = !isUnifiedSidebar && previousSize > 1 && next.any { it.hostId == orderingHost }
            if (replaced == null && next.size > 1) {
                if (!keepExplicitFilter) chooseOrderingHost(ThreadGrouping.ALL_HOSTS)
            } else if ((!isUnifiedSidebar || next.size == 1) && orderingHost != welcomed.hostId) {
                chooseOrderingHost(welcomed.hostId)
            }
        }
    }

    private fun pruneRoutesFor(hostId: String) {
        for (tab in paths.keys.toList()) {
            paths[tab] = paths[tab].orEmpty().filterNot { it.host == hostId }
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
        store.start()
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
        freshness.backgrounded(SystemClock.elapsedRealtime())
        updates.onBackgrounded()
        val relay = multiRelay ?: return
        pauseJob?.cancel()
        pauseJob =
            scope.launch {
                delay(backgroundPauseDelayMillis)
                if (pairingState is PairingState.Pairing) return@launch
                if (relay.pause()) {
                    iroh.releaseAll(keep = relay.activePairingEndpoints())
                }
            }
    }

    /**
     * After more than a moment in the background connections are resumed/replaced rather than
     * trusted: the store then shows connecting and loads every host again. A short absence only
     * probes and resyncs.
     */
    internal fun foregrounded() {
        pauseJob?.cancel()
        pauseJob = null
        networkChanges.foregrounded()
        removals.attempt()
        updates.onForegrounded()
        val relay = multiRelay
        when (freshness.foregrounded(SystemClock.elapsedRealtime())) {
            SocketCheck.Replace -> {
                if (relay != null) scope.launch { relay.resume(fresh = true) }
                else store.reconnectNow(fresh = true)
            }
            SocketCheck.ProbeAndResync -> {
                if (relay != null) scope.launch { relay.resume(fresh = false) }
                else store.reconnectNow()
                if (store.connection.value == ConnectionState.Open) store.resync()
            }
            SocketCheck.ProbeAndSettle -> {
                if (relay != null) scope.launch { relay.resume(fresh = false) }
                else store.reconnectNow()
                store.resyncSettled()
            }
        }
    }

    internal fun saveNavigation() = Bundle().apply {
        putString("tab", selectedTab.name)
        putBoolean("settings", showSettings)
        putBoolean("addComputer", showAddComputer)
        pairingTarget?.let { target ->
            putString("pairingTargetHostId", target.hostId)
            target.hostName?.let { putString("pairingTargetHostName", it) }
        }
        for ((tab, stack) in paths) {
            putStringArrayList(tab.name, ArrayList(stack.flatMap { listOf(it.host, it.thread) }))
        }
    }

    internal fun restoreNavigation(state: Bundle) {
        paths.clear()
        for (tab in AppTab.entries) {
            val keys = state.getStringArrayList(tab.name).orEmpty()
            paths[tab] = keys.chunked(2).mapNotNull { pair ->
                pair.getOrNull(1)?.let { ThreadKey(pair.first(), it) }
            }
        }
        selectedTab = AppTab.entries.firstOrNull { it.name == state.getString("tab") } ?: AppTab.Threads
        showSettings = state.getBoolean("settings")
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

    internal fun retains(key: ThreadKey) = paths.values.any { key in it }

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

    fun open(key: ThreadKey) {
        if (route != key) paths[selectedTab] = paths[selectedTab].orEmpty() + key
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

    fun chooseOrderingHost(id: String) {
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
    private val lazyModel = lazy { AppModel(this).also { it.start() } }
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
