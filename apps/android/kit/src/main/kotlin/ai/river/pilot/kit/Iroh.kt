package ai.river.pilot.kit

import java.io.IOException
import java.security.GeneralSecurityException
import java.security.InvalidKeyException
import java.security.KeyStoreException
import java.security.MessageDigest
import java.security.UnrecoverableKeyException
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import uniffi.river_pilot_mobile_ffi.DaemonAddress
import uniffi.river_pilot_mobile_ffi.DeviceSigner
import uniffi.river_pilot_mobile_ffi.DialEvent
import uniffi.river_pilot_mobile_ffi.Lookup as CoreLookup
import uniffi.river_pilot_mobile_ffi.PairingClaim as CoreClaim
import uniffi.river_pilot_mobile_ffi.PairingLink as CorePairingLink
import uniffi.river_pilot_mobile_ffi.PathInfo
import uniffi.river_pilot_mobile_ffi.PathKind
import uniffi.river_pilot_mobile_ffi.PhoneClientInterface
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.RaceOutcome
import uniffi.river_pilot_mobile_ffi.Session
import uniffi.river_pilot_mobile_ffi.SessionEvent
import uniffi.river_pilot_mobile_ffi.SignerException
import uniffi.river_pilot_mobile_ffi.Welcome
import uniffi.river_pilot_mobile_ffi.WssAddress
import uniffi.river_pilot_mobile_ffi.parsePairingLink

/**
 * This phone's Iroh endpoints (river-pilot-mobile-ffi's `PhoneClient`): one per River Pilot it is
 * paired with or still removing itself from, each with that pairing's own transport key, started
 * the first time that River Pilot is dialled. Every one hears each network change. The device key,
 * which signs every hello, is the same for all, and is never deleted here.
 */
class IrohEndpoints(
    /** The transport key file of the pairing named `slot` (see [slot]). */
    private val keys: (slot: String) -> TransportKeyFile,
    private val deviceKey: () -> DeviceKey,
    private val start: (transportSecret: ByteArray, signer: DeviceSigner) -> PhoneClientInterface,
) {
    private val lock = Any()
    private val running = HashMap<String, IrohEndpoint>()
    private val latestPath = MutableStateFlow<IrohPath?>(null)
    private val endpointPaths = MutableStateFlow<Map<String, IrohPath>>(emptyMap())

    /** The endpoint id whose connection last set [path]. */
    @Volatile private var pathOf: String? = null

    /** The path of the latest Iroh connection (for single-endpoint callers). */
    val path: StateFlow<IrohPath?> = latestPath

    /** The live Iroh path per endpoint ID, for multi-computer Settings. */
    val paths: StateFlow<Map<String, IrohPath>> = endpointPaths

    /**
     * The endpoint for the River Pilot `endpointId`; its transport key is made when it starts, if
     * there is none.
     */
    fun endpoint(endpointId: String): IrohEndpoint =
        synchronized(lock) {
            running.getOrPut(endpointId) { IrohEndpoint(keys(slot(endpointId)), deviceKey, start) }
        }

    /**
     * The route the app's connection takes to the River Pilot at `address`: Settings shows its
     * path.
     */
    fun route(address: RiverPilotAddress.Iroh): DirectRoute =
        IrohRoute(address, endpoint(address.endpointId)::client) { path ->
            synchronized(lock) {
                pathOf = address.endpointId
                latestPath.value = path
                endpointPaths.value = endpointPaths.value + (address.endpointId to path)
            }
        }

    /**
     * The app's connection is on the pinned `wss://` path now: Settings shows no Iroh path for
     * `endpointId` (or for the latest path when `endpointId` is null).
     */
    fun leftIroh(endpointId: String? = null) {
        synchronized(lock) {
            if (endpointId == null) {
                pathOf = null
                latestPath.value = null
            } else {
                endpointPaths.value = endpointPaths.value - endpointId
                if (pathOf == endpointId) {
                    pathOf = null
                    latestPath.value = null
                }
            }
        }
    }

    /** A route for a one-off connection, as a pending removal makes: Settings does not show it. */
    fun quietRoute(address: RiverPilotAddress.Iroh): DirectRoute =
        IrohRoute(address, endpoint(address.endpointId)::client) {}

    /**
     * Tells every running endpoint the phone's network changed; it costs nothing when nothing did.
     */
    fun networkChange() {
        for (endpoint in synchronized(lock) { running.values.toList() }) endpoint.networkChange()
    }

    /** What the running endpoint for `endpointId` reports for diagnostics, or null if not started. */
    fun diagnostics(endpointId: String): IrohDiagnostics? =
        synchronized(lock) { running[endpointId] }?.diagnostics()

    /**
     * Shuts the endpoint for `endpointId` down and keeps its transport key, for a pairing still
     * being removed or while paused in the background.
     */
    fun release(endpointId: String) {
        val stopping =
            synchronized(lock) {
                endpointPaths.value = endpointPaths.value - endpointId
                if (pathOf == endpointId) {
                    pathOf = null
                    latestPath.value = null
                }
                running.remove(endpointId)
            }
        stopping?.stop()
    }

    /** Shuts down every running endpoint except those in `keep`, keeping their transport keys. */
    fun releaseAll(keep: Set<String> = emptySet()) {
        val stopping =
            synchronized(lock) {
                val ids = running.keys.filterNot { it in keep }
                ids.mapNotNull { id ->
                    endpointPaths.value = endpointPaths.value - id
                    if (pathOf == id) {
                        pathOf = null
                        latestPath.value = null
                    }
                    running.remove(id)
                }
            }
        for (endpoint in stopping) endpoint.stop()
    }

    /**
     * Shuts the endpoint for `endpointId` down and deletes its transport key, as ending that
     * pairing does. The device key stays: it is this phone's identity.
     */
    fun forget(endpointId: String) {
        val endpoint =
            synchronized(lock) {
                endpointPaths.value = endpointPaths.value - endpointId
                if (pathOf == endpointId) {
                    pathOf = null
                    latestPath.value = null
                }
                running.remove(endpointId)
            } ?: IrohEndpoint(keys(slot(endpointId)), deviceKey, start)
        endpoint.forget()
    }

    companion object {
        /**
         * A name for the pairing with `endpointId` that is safe as a file name and a Keystore
         * alias.
         */
        fun slot(endpointId: String): String =
            MessageDigest.getInstance("SHA-256")
                .digest(endpointId.toByteArray())
                .joinToString("") { "%02x".format(it) }
                .take(32)
    }
}

/**
 * One pairing's Iroh endpoint (river-pilot-mobile-ffi's `PhoneClient`), started the first time its
 * River Pilot is dialled, from the pairing's transport key and this phone's device key.
 */
class IrohEndpoint(
    private val keys: TransportKeyFile,
    private val deviceKey: () -> DeviceKey,
    private val start: (transportSecret: ByteArray, signer: DeviceSigner) -> PhoneClientInterface,
) {
    private val lock = Any()
    private var client: PhoneClientInterface? = null

    /** The endpoint, started the first time; its transport key is made then if there is none. */
    fun client(): PhoneClientInterface =
        synchronized(lock) {
            client
                ?: run {
                        val key = deviceKey()
                        val secret = keys.load(key.publicKey)
                        try {
                            start(secret, DeviceKeySigner(key))
                        } finally {
                            secret.fill(0)
                        }
                    }
                    .also { client = it }
        }

    /** Tells a running endpoint the phone's network changed. */
    fun networkChange() {
        synchronized(lock) { client }?.networkChange()
    }

    /** Public endpoint diagnostics for Settings / support, or null if not started. */
    fun diagnostics(): IrohDiagnostics? =
        synchronized(lock) { client }?.diagnostics()?.let { d ->
            IrohDiagnostics(
                transportId = d.transportId,
                homeRelay = d.homeRelay?.takeIf { it.isNotBlank() },
                lastError = d.lastError?.takeIf { it.isNotBlank() },
            )
        }

    /** Shuts the endpoint down, ending every dial and session; the transport key stays. */
    fun stop() {
        val ending = synchronized(lock) { client.also { client = null } }
        ending?.shutdown()
        // Drops this side's handle on the generated object; a fake may have none.
        (ending as? AutoCloseable)?.close()
    }

    /** Shuts the endpoint down and deletes the transport key and the key that sealed it. */
    fun forget() {
        stop()
        keys.forget()
    }
}

/** Public Iroh endpoint diagnostics for Settings and support export (never carries keys or codes). */
data class IrohDiagnostics(
    val transportId: String,
    val homeRelay: String?,
    val lastError: String?,
)

/** An Iroh connection's path, as Settings shows it. */
data class IrohPath(
    val kind: Kind,
    /** The peer's address on a direct path, or the relay on a relayed one. */
    val remote: String?,
) {
    enum class Kind {
        Direct,
        Relayed,
        None,
    }

    val description: String
        get() =
            when (kind) {
                Kind.Direct -> "Iroh, direct" + (remote?.let { " ($it)" } ?: "")
                Kind.Relayed -> "Iroh, relayed" + (remote?.let { " via $it" } ?: "")
                Kind.None -> "Iroh, no path yet"
            }

    companion object {
        fun of(path: PathInfo) =
            IrohPath(
                when (path.kind) {
                    PathKind.DIRECT -> Kind.Direct
                    PathKind.RELAYED -> Kind.Relayed
                    PathKind.NONE -> Kind.None
                },
                // Empty while there is no path.
                path.remote.ifEmpty { null },
            )
    }
}

/**
 * A River Pilot reached over Iroh: a dial to its endpoint id, with the hello the native core signs
 * with this phone's device key, and the Allow step when a pairing code is spent. The dial has no
 * deadline of the app's own: only QUIC's idle timeout and a cancel end it.
 */
class IrohRoute(
    private val address: RiverPilotAddress.Iroh,
    private val client: () -> PhoneClientInterface,
    /** Hears the path of each connection this route admits, as it changes. */
    private val paths: (IrohPath) -> Unit,
) : DirectRoute {
    override val hasConnectDeadline: Boolean
        get() = false

    override suspend fun admit(
        request: RelayRequest,
        claim: PairingClaim?,
        confirm: (digits: String) -> Unit,
    ): Admission {
        val endpoint =
            try {
                client()
            } catch (failure: PhoneException) {
                // The core refused what it was given (a transport key it cannot take): it would
                // again.
                throw failure.meaning()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // The transport key could not be read, sealed or saved, or the Keystore failed
                // (`GeneralSecurityException`): worth trying again, as a failed connect is.
                throw failure as? IOException
                    ?: IOException(
                        "This phone’s keys could not be used: ${failure.message}",
                        failure,
                    )
            } catch (missing: LinkageError) {
                // JNA found no native library: this build was made without it.
                throw DirectRefusal(
                    Direct.INCOMPATIBLE,
                    "This build of River Pilot can’t connect over Iroh: its native library is missing.",
                )
            }
        val dial =
            try {
                // The core's PairingClaim prints its code in toString: it goes straight into the
                // dial, and is never kept, logged or shown.
                endpoint.connect(
                    address.sanitized().daemon(),
                    claim?.let { CoreClaim(it.code, it.name) },
                )
            } catch (failure: PhoneException) {
                throw failure.meaning()
            }
        var welcomed = false
        try {
            while (true) {
                when (val event = dial.next()) {
                    is DialEvent.AwaitingApproval -> confirm(event.digits)
                    is DialEvent.Welcomed -> {
                        welcomed = true
                        return owning(event.session) {
                            val pairing = welcomed(event.welcome)
                            Admission(
                                IrohConnection(
                                    event.session,
                                    checkNotNull(pairing.iroh),
                                    client,
                                    paths,
                                    ::welcomed,
                                ),
                                pairing,
                            )
                        }
                    }
                }
            }
        } catch (cancelled: CancellationException) {
            // The user's Cancel, or a new pairing in this one's place: the computer ends the
            // attempt and closes its code (4007). Leaving the app or a lock never cancels it: the
            // client holds a pairing's open then (`DirectLink.holdsOpening`).
            if (!welcomed) dial.cancel()
            throw cancelled
        } catch (failure: PhoneException) {
            throw failure.meaning()
        } finally {
            // Over: dropped (the computer keeps the attempt, for a dial with the same code to
            // reattach), refused, cancelled, or welcomed with its session handed on.
            dial.close()
        }
    }

    /**
     * The pairing a welcome describes: the relays, lookup and addresses the River Pilot gave, never
     * a link's hints, sanitized so malformed relays or addresses cannot poison a saved pairing.
     */
    private fun welcomed(welcome: Welcome): DirectPairing =
        DirectPairing(
            pinned = welcome.wss?.pinned(),
            iroh =
                RiverPilotAddress.Iroh(
                        address.endpointId,
                        welcome.relays,
                        welcome.lookup.kit(),
                        welcome.addrs,
                    )
                    .sanitized(),
            hostId = welcome.hostId,
            hostName = welcome.hostName,
            device = welcome.device,
            fallback = welcome.fallback?.pinned(),
        )
}

/**
 * A `wss://` address and pin as the native core gives them, only if a pinned route would dial it.
 */
private fun WssAddress.pinned(): RiverPilotAddress.Pinned? =
    takeIf { it.pin.size == Direct.PIN_BYTES && it.url.startsWith("wss://") }
        ?.let { RiverPilotAddress.Pinned(it.url, it.pin) }

/**
 * An admitted Iroh session as `RelayClient` uses a WebSocket: one client frame per message. QUIC
 * keeps it alive, so the client sends it no timed pings. After time away it races a ping on itself
 * against a fresh dial (`Race`), and it passes on the River Pilot's new relays, lookup and
 * addresses as they change.
 */
internal class IrohConnection(
    private val session: Session,
    private val daemon: RiverPilotAddress.Iroh,
    private val client: () -> PhoneClientInterface,
    private val paths: (IrohPath) -> Unit,
    private val welcomed: (Welcome) -> DirectPairing,
) : WebSocketConnection, Racing, MovingRiverPilot {
    @Volatile private var current = daemon

    @Volatile private var moved: ((RiverPilotAddress.Iroh) -> Unit)? = null

    /** Completes when the race under way on this session has its outcome. */
    private val racing = AtomicReference<CompletableDeferred<Unit>?>(null)

    /** Whether Settings heard this connection's path: once it is in use, never while it waits. */
    @Volatile private var shown = false

    override val keepsItselfAlive: Boolean
        get() = true

    /** Its endpoint hears each network change (`network_change`) and moves the path itself. */
    override val followsNetworkChanges: Boolean
        get() = true

    override val ended: Boolean
        get() = session.isClosed()

    override suspend fun send(text: String) =
        try {
            session.send(text)
        } catch (failure: PhoneException) {
            throw failure.meaning()
        }

    override suspend fun receive(): String {
        // The client reads a connection once it uses it: a dial beside `wss://`, a race's winner
        // waiting to be handed out, or one turned away, never shows its path.
        if (!shown) {
            shown = true
            paths(IrohPath.of(session.path()))
        }
        while (true) {
            val event =
                try {
                    session.recv()
                } catch (failure: PhoneException) {
                    // A race in flight closes the session it lost: its outcome says what comes
                    // next.
                    racing.get()?.await()
                    throw failure.meaning()
                }
            when (event) {
                is SessionEvent.Frame -> return event.text
                is SessionEvent.PathChanged -> paths(IrohPath.of(event.path))
                is SessionEvent.SettingsChanged -> {
                    val sanitizedRelays = sanitizeRelays(event.relays)
                    val sanitizedAddrs = sanitizeAddrs(event.addrs)
                    val next =
                        current.copy(
                            // A legitimately empty list clears relays/addrs; a non-empty list whose
                            // entries were all malformed keeps the working ones instead of wiping
                            // them out.
                            relays =
                                if (event.relays.isNotEmpty() && sanitizedRelays.isEmpty()) {
                                    current.relays
                                } else {
                                    sanitizedRelays
                                },
                            lookup = sanitizeLookup(event.lookup.kit()),
                            addrs =
                                if (event.addrs.isNotEmpty() && sanitizedAddrs.isEmpty()) {
                                    current.addrs
                                } else {
                                    sanitizedAddrs
                                },
                        )
                    if (next != current) {
                        current = next
                        moved?.invoke(next)
                    }
                }
            }
        }
    }

    override suspend fun ping() =
        try {
            session.ping()
        } catch (failure: PhoneException) {
            throw failure.meaning()
        }

    override fun seal() {
        session.shutdown()
    }

    override fun close() {
        session.shutdown()
        session.close()
    }

    override fun follow(moved: (RiverPilotAddress.Iroh) -> Unit) {
        this.moved = moved
    }

    override suspend fun race(): Admission? {
        val done = CompletableDeferred<Unit>()
        racing.set(done)
        try {
            val race =
                try {
                    client().resume(session, current.sanitized().daemon())
                } catch (failure: PhoneException) {
                    throw failure.meaning()
                }
            var settled = false
            try {
                val outcome = race.outcome()
                settled = true
                return when (outcome) {
                    RaceOutcome.Kept -> null
                    is RaceOutcome.Replaced ->
                        owning(outcome.session) {
                            val pairing = welcomed(outcome.welcome)
                            Admission(
                                IrohConnection(
                                    outcome.session,
                                    checkNotNull(pairing.iroh),
                                    client,
                                    paths,
                                    welcomed,
                                ),
                                pairing,
                            )
                        }
                }
            } catch (failure: PhoneException) {
                throw failure.meaning()
            } finally {
                if (!settled) race.cancel()
                race.close()
            }
        } finally {
            done.complete(Unit)
            racing.compareAndSet(done, null)
        }
    }
}

/** What becomes of a replaced pairing's Iroh endpoint. */
enum class EndpointFate {
    /** It stops; its transport key stays. */
    Released,

    /** It stops, and its transport key goes. */
    Forgotten,
}

/**
 * What becomes of the Iroh endpoint `before` used once `next` replaces it as this phone's pairing,
 * or null when it carries on. Rolled back to `wss://`-first, it stops and keeps its transport key,
 * for the move back: only as it rolls back, when nothing dials it. Replaced by another
 * River Pilot's pairing, or forgotten, its transport key goes too, unless that River Pilot is still
 * to be told it was forgotten (`removing`), whose removal uses it.
 */
fun endpointAfter(
    before: DirectPairing,
    next: DirectPairing?,
    removing: (endpointId: String) -> Boolean,
): Pair<String, EndpointFate>? {
    val endpoint = before.iroh?.endpointId ?: return null
    return when {
        next?.iroh?.endpointId == endpoint ->
            if (before.irohFirst && !next.irohFirst) endpoint to EndpointFate.Released else null
        removing(endpoint) -> endpoint to EndpointFate.Released
        else -> endpoint to EndpointFate.Forgotten
    }
}

/**
 * What `wrap` makes of a welcomed `session`; a session it cannot wrap is shut down, never left
 * running.
 */
private inline fun <T> owning(session: Session, wrap: () -> T): T =
    try {
        wrap()
    } catch (failure: Throwable) {
        session.shutdown()
        session.close()
        throw failure
    }

/** This phone's device key as the native core asks for it: once per hello, on a blocking thread. */
class DeviceKeySigner(private val key: DeviceKey) : DeviceSigner {
    override fun publicKey(): ByteArray =
        try {
            key.publicKey
        } catch (failure: Exception) {
            throw SignerException.KeyUnavailable(failure.javaClass.simpleName)
        }

    override fun sign(message: ByteArray): ByteArray =
        try {
            key.sign(message)
        } catch (failure: GeneralSecurityException) {
            // The Keystore lost the key, or it was invalidated: this phone must pair again.
            when (failure) {
                is UnrecoverableKeyException,
                is InvalidKeyException,
                is KeyStoreException ->
                    throw SignerException.KeyUnavailable(failure.javaClass.simpleName)
                else -> throw SignerException.Failed(failure.javaClass.simpleName)
            }
        } catch (failure: Exception) {
            throw SignerException.Failed(failure.javaClass.simpleName)
        }
}

/**
 * What a failure of the native core means to the rest of the kit. A close is the River Pilot's
 * refusal, with its code and reason token, as on `wss://`; a version mismatch, or an address the
 * core cannot use, stops retrying until the user acts; anything else is a failure to reach it,
 * retried on the client's backoff.
 */
internal fun PhoneException.meaning(): Exception =
    when (this) {
        is PhoneException.Closed -> DirectRefusal(code.toInt(), "", reason.ifEmpty { null })
        is PhoneException.Unreachable -> RelayError.NoPath(reason)
        is PhoneException.Cancelled ->
            IOException("The connection to River Pilot was closed on this phone.")
        is PhoneException.Protocol ->
            DirectRefusal(
                Direct.INCOMPATIBLE,
                "This River Pilot and this app speak different versions of the phone protocol ($reason). Update the older one.",
            )
        is PhoneException.Signer ->
            IOException("This phone’s key could not sign the hello ($reason).")
        is PhoneException.InvalidInput ->
            DirectRefusal(Direct.INCOMPATIBLE, "This pairing can’t be used ($reason). Pair again.")
    }

internal fun RiverPilotAddress.Iroh.daemon() =
    DaemonAddress(endpointId, relays, lookup.core(), addrs)

/**
 * This address with only relays (`https` URLs, normalized and unique), lookup (`public`, `none`, or
 * a valid `https` URL), and direct addresses (`ip:port` literals, unique) that the native core's
 * `DaemonAddress::check` accepts. Defense in depth so malformed wire updates can never poison a
 * saved pairing, trigger `PhoneException.InvalidInput`, or skip a `wss://` fallback.
 */
internal fun RiverPilotAddress.Iroh.sanitized(): RiverPilotAddress.Iroh =
    copy(
        relays = sanitizeRelays(relays),
        lookup = sanitizeLookup(lookup),
        addrs = sanitizeAddrs(addrs),
    )

internal fun sanitizeRelays(relays: List<String>): List<String> =
    relays.mapNotNull(::normalizeHttpsUrl).distinct()

internal fun sanitizeLookup(lookup: Lookup): Lookup =
    when (lookup) {
        Lookup.Public -> Lookup.Public
        Lookup.None -> Lookup.None
        is Lookup.Custom -> normalizeHttpsUrl(lookup.url)?.let { Lookup.Custom(it) } ?: Lookup.None
    }

internal fun sanitizeAddrs(addrs: List<String>): List<String> =
    addrs.filter(::isValidSocketAddr).distinct()

private fun normalizeHttpsUrl(raw: String): String? {
    if (raw.isEmpty() || raw.any { it.code < 0x20 || it.code == 0x7F }) return null
    val parsed = raw.toHttpUrlOrNull() ?: return null
    if (parsed.scheme != "https" || parsed.host.isEmpty()) return null
    return parsed.toString()
}

/**
 * Whether `raw` is a concrete `ip:port` literal (`a.b.c.d:port` or `[ipv6]:port`, optional numeric
 * IPv6 scope id) matching Rust's `std::net::SocketAddr::from_str`, with no DNS lookup.
 */
private fun isValidSocketAddr(raw: String): Boolean {
    if (raw.isEmpty() || raw.any { it.code <= 0x20 || it.code == 0x7F }) return false
    return if (raw.startsWith('[')) {
        val close = raw.indexOf(']')
        if (close <= 1 || raw.getOrNull(close + 1) != ':') return false
        val hostPart = raw.substring(1, close)
        val portPart = raw.substring(close + 2)
        val percent = hostPart.indexOf('%')
        val ipPart =
            if (percent >= 0) {
                if (hostPart.indexOf('%', percent + 1) >= 0) return false
                val scope = hostPart.substring(percent + 1)
                if (
                    scope.isEmpty() ||
                        scope.length > 10 ||
                        !scope.all { it in '0'..'9' } ||
                        scope.toULongOrNull() !in 0UL..0xFFFF_FFFFUL
                ) {
                    return false
                }
                hostPart.substring(0, percent)
            } else {
                hostPart
            }
        isValidIpv6(ipPart) && isValidPort(portPart)
    } else {
        val colon = raw.indexOf(':')
        if (colon <= 0 || colon != raw.lastIndexOf(':')) return false
        isValidIpv4(raw.substring(0, colon)) && isValidPort(raw.substring(colon + 1))
    }
}

private fun isValidPort(port: String): Boolean =
    port.isNotEmpty() &&
        port.length <= 5 &&
        port.all { it in '0'..'9' } &&
        (port.length == 1 || port[0] != '0') &&
        port.toIntOrNull() in 0..65535

private fun isValidIpv4(host: String): Boolean {
    val parts = host.split('.')
    if (parts.size != 4) return false
    return parts.all { part ->
        part.isNotEmpty() &&
            part.length <= 3 &&
            part.all { it in '0'..'9' } &&
            (part.length == 1 || part[0] != '0') &&
            part.toIntOrNull() in 0..255
    }
}

private fun isValidIpv6(host: String): Boolean {
    if (host.isEmpty() || ":::" in host) return false
    val halves = host.split("::")
    if (halves.size > 2) return false
    fun countGroups(part: String, allowIpv4Tail: Boolean): Int? {
        if (part.isEmpty()) return 0
        if (part.startsWith(':') || part.endsWith(':')) return null
        val segments = part.split(':')
        var groups = 0
        for ((index, segment) in segments.withIndex()) {
            if ('.' in segment) {
                if (!allowIpv4Tail || index != segments.lastIndex || !isValidIpv4(segment)) {
                    return null
                }
                groups += 2
            } else {
                val hex =
                    segment.length in 1..4 &&
                        segment.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
                if (!hex) return null
                groups += 1
            }
        }
        return groups
    }
    return if (halves.size == 1) {
        countGroups(halves[0], allowIpv4Tail = true) == 8
    } else {
        val left = countGroups(halves[0], allowIpv4Tail = false) ?: return false
        val right = countGroups(halves[1], allowIpv4Tail = true) ?: return false
        left + right < 8
    }
}

/**
 * Whether the native core would dial this address: an endpoint id that reads, https relays, a
 * lookup that is `public`, `none` or an https URL, and `ip:port` addresses. The core answers it
 * itself, through its reader of version 2 links (`DaemonAddress::check`), so the rules are its own.
 * Without the native library, nothing is.
 */
internal fun RiverPilotAddress.Iroh.dialable(): Boolean {
    fun encoded(text: String) = java.net.URLEncoder.encode(text, Charsets.UTF_8.name())
    val link = buildString {
        append("river-pilot://pair?v=2&node=").append(encoded(endpointId))
        for (relay in relays) append("&relay=").append(encoded(relay))
        for (addr in addrs) append("&addr=").append(encoded(addr))
        append("&lookup=").append(encoded(lookup.saved))
        // A link's own fields, which the check does not read.
        append("&code=c&host=h&name=n")
    }
    return try {
        parsePairingLink(link) is CorePairingLink.V2
    } catch (refused: PhoneException) {
        false
    } catch (missing: LinkageError) {
        false
    }
}

internal fun DaemonAddress.kit() = RiverPilotAddress.Iroh(endpointId, relays, lookup.kit(), addrs)

internal fun Lookup.core(): CoreLookup =
    when (this) {
        Lookup.Public -> CoreLookup.Public
        Lookup.None -> CoreLookup.None
        is Lookup.Custom -> CoreLookup.Custom(url)
    }

internal fun CoreLookup.kit(): Lookup =
    when (this) {
        CoreLookup.Public -> Lookup.Public
        CoreLookup.None -> Lookup.None
        is CoreLookup.Custom -> Lookup.Custom(url)
    }
