package ai.river.pilot

import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardStore
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.IrohEndpoints
import ai.river.pilot.kit.PendingRemovals
import ai.river.pilot.kit.sameRiverPilotAs
import ai.river.pilot.kit.transportKeyEndedBy
import ai.river.pilot.kit.unpairOnce
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.MobileCore
import ai.river.pilot.kit.endpointAfter
import ai.river.pilot.kit.NetworkFollower
import ai.river.pilot.kit.TransportKeyFile
import ai.river.pilot.kit.NetworkMonitor
import ai.river.pilot.kit.OkHttpWebSocketOpener
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PinnedRoute
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.QuestionDrafts
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.DirectLink
import ai.river.pilot.kit.EndpointFate
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.PairingProjection
import ai.river.pilot.kit.PairingLinkProblem
import ai.river.pilot.kit.SocketCheck
import ai.river.pilot.kit.SocketFreshness
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.ui.trimPictureCache
import androidx.annotation.StringRes
import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import androidx.core.content.edit
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import uniffi.river_pilot_mobile_ffi.DeviceInfo
import uniffi.river_pilot_mobile_ffi.EndpointConfig
import uniffi.river_pilot_mobile_ffi.PhoneClient
import uniffi.river_pilot_mobile_ffi.Platform
import uniffi.river_pilot_mobile_ffi.newTransportSecret
import java.io.File

enum class AppTab(
    @get:StringRes val titleResource: Int,
) {
    Threads(R.string.tab_threads),
    PullRequests(R.string.tab_pull_requests),
    Search(R.string.tab_search),
}

enum class Appearance { System, Light, Dark }

/**
 * The one object the screens share: the store, the route, and the lifecycle
 * and network plumbing that drives them. Everything runs on the main thread;
 * the client parses frames and the store decodes payloads off it.
 */
class AppModel(
    private val application: Application,
    relayClient: RelayClient? = null,
    /** How each River Pilot is reached; tests stand a protocol fake in for a route. */
    routes: ((RiverPilotAddress) -> DirectRoute)? = null,
    /** The phone's network changes; tests stand a fake in for `ConnectivityManager`. */
    private val network: NetworkMonitor = ConnectivityNetworkMonitor(application),
    /** How pairing links are read; tests stand a fake in when the native library is absent. */
    private val parseLink: (String) -> PairingLink = PairingLink::parse,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val preferences = application.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)

    val store: ThreadStore
    val dashboard = DashboardStore()
    private val pairings = PairingPreferences(application)

    /** The River Pilot this phone connects to; `null` until it pairs. */
    var pairing by mutableStateOf(pairings.load())
        private set

    /** Pairing from a link now, or how the last attempt ended. */
    var pairingState by mutableStateOf<PairingState>(PairingState.Idle)
        private set

    /** Counts completed pairing attempts so pairing forms clear consumed links even on same-host re-pairing. */
    var pairingCompletions by mutableIntStateOf(0)
        private set

    /** Why this phone is no longer paired, for the pairing screen to say. */
    var notice by mutableStateOf<String?>(null)
        private set

    /**
     * A pairing link another app opened River Pilot with, waiting for the user to
     * confirm it: a web page could open one that names someone else's River Pilot.
     */
    var offeredLink by mutableStateOf<PairingLink?>(null)

    /** Whether the app has somewhere to connect: a paired River Pilot. */
    val connects: Boolean get() = pairing != null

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
                TransportKeyFile(File(application.noBackupFilesDir, "river-pilot-transport/$slot"), KeystoreSecretWrap(application, "$TRANSPORT_WRAP-$slot")) {
                    newTransportSecret()
                }
            },
            { KeystoreDeviceKey.loadOrCreate(application) },
        ) { secret, signer -> PhoneClient(secret, signer, deviceInfo(), EndpointConfig(portMapping = true)) }

    /** The path of the latest Iroh connection, for Settings. */
    val irohPath: StateFlow<IrohPath?> get() = iroh.path

    /**
     * The River Pilot instances this phone forgot but could not tell yet: each is told on the next launch,
     * return to the front or network change, and only then is its transport key deleted.
     */
    private val removals =
        PendingRemovals(
            pairings.removing,
            scope,
            unpair = { removing ->
                try {
                    unpairOnce(removing, { address -> route(address, quiet = true) }, Dispatchers.Default.limitedParallelism(1))
                } finally {
                    // Between tries its endpoint stops; its transport key stays.
                    removing.iroh?.let { address -> if (pairing?.iroh?.endpointId != address.endpointId) iroh.release(address.endpointId) }
                }
            },
            removed = { done -> done.iroh?.endpointId?.let { forgetTransportKey(it) } },
        )

    private val direct: DirectLink =
        DirectLink(
            saved = pairing,
            routes = routes ?: { address -> route(address) },
            // Iroh did not get through, or the River Pilot was rolled back: its endpoint stops until the
            // next dial starts it again.
            irohIdle = { endpoint -> iroh.release(endpoint) },
            events = { event ->
                // Called right after the change it reports, under the link's
                // lock: the epoch read here is the event's.
                val at = direct.epoch
                scope.launch { linkEvent(event, at) }
            },
        )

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
                    // On wss:// now, as before the move or after a fallback: Settings shows no Iroh path.
                    object : DirectRoute by pinned {
                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ) = pinned.admit(request, claim, confirm).also { iroh.leftIroh() }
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
    var startupError by mutableStateOf<String?>(null)
        private set
    var orderingHost by mutableStateOf(preferences.getString(ORDERING_HOST, "").orEmpty())
        private set

    var sidebarNeedsYou by mutableStateOf(preferences.getBoolean("sidebarNeedsYou", false))
        private set

    fun filterSidebar(needsYou: Boolean) {
        sidebarNeedsYou = needsYou
        preferences.edit { putBoolean("sidebarNeedsYou", needsYou) }
    }

    private var started = false

    /**
     * What each change of the phone's network does: a switch (another default network, the same
     * one back after a loss, or a VPN coming or going) replaces a WebSocket with a fresh one and
     * leaves an Iroh session as it is; every change reaches the Iroh endpoints and what subscribes.
     */
    internal val networkChanges =
        NetworkFollower { store.networkSwitched() }.also {
            // Every Iroh endpoint, a pairing's waiting for Allow included, also hears the app come
            // back to the front.
            it.subscribeEndpoint { iroh.networkChange() }
            it.subscribe {
                // A pairing still on wss:// whose River Pilot offers Iroh tries Iroh again, beside it.
                direct.networkChanged()
                removals.attempt()
            }
        }

    /** Phones were turned off on the River Pilot, or its certificate changed: only the user reconnects, not the network. */
    private var suspended = false
    private val freshness = SocketFreshness(STALE_AFTER_MILLIS, REPLACED_RECENTLY_MILLIS)
    private val connectivity: ConnectivityManager? = application.getSystemService(ConnectivityManager::class.java)

    init {
        // `DirectLink` connects to the paired River Pilot's own address; this one is never dialled.
        val client = relayClient ?: RelayClient(UNPAIRED_URL, direct, Dispatchers.Default.limitedParallelism(1))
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
            pair(parseLink(text))
        } catch (problem: PairingLinkProblem) {
            notice = null
            pairingState = PairingState.Failed(problem.message.orEmpty())
        }
    }

    /** The River Pilot paired before stays until the new one welcomes this phone. */
    internal fun pair(link: PairingLink) {
        suspended = false
        // Each attempt shows only its own outcome: what an earlier pairing ended with goes.
        notice = null
        pairingState = PairingState.Pairing(link.displayName("River Pilot"))
        val attempt = ++pairingAttempt
        scope.launch {
            // Pairing a River Pilot this phone is still removing itself from: the new pairing wins. A
            // try under way ends, its connection closed, before the first dial, so no `unpair`
            // from it can reach the River Pilot after the new pairing. With none, this runs at once.
            removals.clear { it.sameRiverPilotAs(link) }
            // Cancelled or replaced meanwhile.
            if (attempt != pairingAttempt) return@launch
            direct.pair(link, deviceName())
            store.reconnectNow(fresh = true)
        }
    }

    /** Counts pairing attempts, so one the user replaced or cancelled never starts late. */
    private var pairingAttempt = 0L

    /** Clears a pairing attempt's failure once the user has read it. */
    fun dismissPairingFailure() {
        if (pairingState is PairingState.Failed) pairingState = PairingState.Idle
    }

    /** Stops pairing from a link. A code already sent may still have paired, which Settings → Phones on the computer shows. */
    fun cancelPairing() {
        pairingAttempt += 1
        direct.cancelPairing()
        pairingState = PairingState.Idle
        store.reconnectNow(fresh = true)
    }

    /**
     * Unpairs: forgets the River Pilot here at once, and tells it. Until it has heard (`unpair`, on a
     * connection of its own) or already forgot this phone, the pairing stays marked `removing`,
     * and is told on the next launch, return to the front or network change; then its transport
     * key goes. The device key stays.
     */
    fun forget() {
        val current = pairing ?: return
        // Saved first: a phone that dies now still tells the River Pilot on its next launch.
        removals.mark(current)
        direct.forget()
        settle(null)
        store.reconnectNow(fresh = true)
        removals.attempt()
    }

    /** Applies a link event, emitted at link epoch `emittedAt`, as the link is now: see [PairingProjection]. */
    private fun linkEvent(
        event: DirectLink.Event,
        emittedAt: Long,
    ) {
        val outcome = PairingProjection.apply(event, emittedAt, direct.snapshot())
        settle(outcome.pairing)
        // Removed on the computer (4001): the pairing's transport key goes with it.
        transportKeyEndedBy(event, pairing)?.let { forgetTransportKey(it) }
        if (outcome.clearsNotice) notice = null
        outcome.notice?.let { notice = it }
        val failure = outcome.failure
        if (failure != null) {
            pairingState = PairingState.Failed(failure)
        } else if (outcome.attemptEnded) {
            if (event is DirectLink.Event.Paired) pairingCompletions += 1
            pairingState = PairingState.Idle
        }
        (pairingState as? PairingState.Pairing)?.let { attempt -> if (outcome.confirms) pairingState = attempt.copy(digits = outcome.digits) }
        if (outcome.suspend) suspended = true
    }

    /** Shows and saves `next`, the pairing the link has settled on. */
    private fun settle(next: DirectPairing?) {
        if (next == pairing) return
        val before = pairing
        // Paired again with a River Pilot still marked: the new pairing wins.
        if (next != null) removals.drop { it.sameRiverPilotAs(next) }
        if (next == null) pairings.clear() else pairings.save(next)
        pairing = next
        before?.let { stopUsing(it, next) }
        // The new River Pilot's threads, not the last one's.
        if (next != null && orderingHost != next.hostId) chooseOrderingHost(next.hostId)
        // Each tab keeps only the threads of the River Pilot now paired.
        for (tab in paths.keys.toList()) paths[tab] = paths[tab].orEmpty().filter { PairingProjection.route(it, next) != null }
    }

    /** What this phone no longer uses over Iroh once `next` replaces `before` stops ([endpointAfter]). */
    private fun stopUsing(
        before: DirectPairing,
        next: DirectPairing?,
    ) {
        val (endpoint, fate) =
            endpointAfter(before, next) { endpoint -> pairings.removing.load().any { it.iroh?.endpointId == endpoint } } ?: return
        when (fate) {
            EndpointFate.Released -> iroh.release(endpoint)
            EndpointFate.Forgotten -> forgetTransportKey(endpoint)
        }
    }

    /**
     * Shuts the Iroh endpoint for `endpointId` down and deletes its transport key and the Keystore key that
     * sealed it, off the main thread; the device key stays. A key that could not be deleted
     * grants nothing on its own: every connection also needs the device key's signature.
     */
    private fun forgetTransportKey(endpointId: String) {
        // Paired with that River Pilot again meanwhile: the new pairing keeps it.
        if (pairing?.iroh?.endpointId == endpointId) return
        scope.launch(Dispatchers.IO) { runCatching { iroh.forget(endpointId) } }
    }

    private fun deviceName(): String =
        Settings.Global.getString(application.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: listOf(Build.MANUFACTURER.replaceFirstChar { it.uppercase() }, Build.MODEL).joinToString(" ")

    fun start() {
        if (started) return
        started = true
        store.start()
        // The app's launch: one try at each River Pilot still being told it was forgotten.
        removals.attempt()
        ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = foregrounded()

                override fun onStop(owner: LifecycleOwner) {
                    freshness.backgrounded(SystemClock.elapsedRealtime())
                }
            },
        )
        network.start { change -> scope.launch { networkChanges.changed(change, suspended) } }
    }

    /**
     * After more than a moment in the background the socket is replaced, not trusted: the store
     * then shows that it is connecting and loads every host again. A short absence only probes and
     * resyncs. A socket replaced a moment ago is kept with the loads on it, and the hosts that
     * have nothing loading are reloaded.
     */
    private fun foregrounded() {
        suspended = false
        networkChanges.foregrounded()
        removals.attempt()
        when (freshness.foregrounded(SystemClock.elapsedRealtime())) {
            SocketCheck.Replace -> store.reconnectNow(fresh = true)
            SocketCheck.ProbeAndResync -> {
                store.reconnectNow()
                if (store.connection.value == ConnectionState.Open) store.resync()
            }
            SocketCheck.ProbeAndSettle -> {
                store.reconnectNow()
                store.resyncSettled()
            }
        }
    }

    internal fun saveNavigation() = Bundle().apply {
        putString("tab", selectedTab.name)
        putBoolean("settings", showSettings)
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
    }

    private companion object {
        const val UNPAIRED_URL = "wss://river-pilot.invalid/client"
        const val ORDERING_HOST = "sidebarOrderingHost"
        const val STALE_AFTER_MILLIS = 5_000L
        const val REPLACED_RECENTLY_MILLIS = 30_000L

        /** The Keystore alias prefix of the keys that seal each pairing's transport key. */
        const val TRANSPORT_WRAP = "river-pilot-transport-wrap"
    }
}

class RiverPilotApplication : Application() {
    private val lazyModel = lazy { AppModel(this).also { it.start() } }
    val model: AppModel get() = lazyModel.value

    /** Why the native library did not load, if it did not: Iroh is then unavailable. */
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
