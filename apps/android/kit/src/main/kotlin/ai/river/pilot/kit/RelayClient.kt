package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ReceiveChannel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.net.URI
import kotlin.math.max
import kotlin.math.min
import kotlin.random.Random

/** One open WebSocket. OkHttp in the app; a scripted stub in tests. */
interface WebSocketConnection {
    suspend fun send(text: String)

    /** The next text frame. Throws when the socket closes. */
    suspend fun receive(): String

    /** Returns once the peer is known to answer; throws when it does not. */
    suspend fun ping()

    /** Stops network I/O. receive() drains accepted frames, then throws. Override this if close() discards unread frames. */
    fun seal() = close()

    /** Disposes the connection and any unread frames, including after seal(). */
    fun close()

    /**
     * Whether the connection finds a silent peer by itself, as an Iroh session does with QUIC's
     * keep-alive and idle timeout. The client then pings it on no timer of its own, and a probe
     * waits for [ping] with no deadline of its own. A WebSocket does not: the client pings it every
     * `RelayTiming.pingEvery` and gives each ping `RelayTiming.pongTimeout`.
     */
    val keepsItselfAlive: Boolean get() = false

    /**
     * Whether [resume] can check this connection after time away, rather than it being replaced
     * unchecked: an Iroh session races a ping on itself against a fresh dial, and keeps whichever
     * answers first. A WebSocket cannot, and is replaced.
     */
    val resumable: Boolean get() = false

    /**
     * Whether the connection follows the phone to another network by itself, as an Iroh session
     * does: its endpoint hears the change and moves the path. A switch of network then leaves it
     * as it is ([RelayClient.networkSwitched]). A WebSocket cannot, and is replaced.
     */
    val followsNetworkChanges: Boolean get() = false

    /**
     * Checks the connection after time away: [Resumed.Kept] when it still answers, or
     * [Resumed.Replaced] when a fresh connection won, which the opener hands out on the next open.
     * Throws when neither got through. Only called when [resumable].
     */
    suspend fun resume(): Resumed = throw UnsupportedOperationException("this connection cannot resume")

    /**
     * Returns once a connection this phone moved to (from `wss://` to Iroh) is ready at the opener,
     * which hands it out on the next open: the client then swaps to it as soon as no call is in
     * flight, failing and replaying nothing. Suspends for as long as the connection lives when
     * there is none, as for most.
     */
    suspend fun replacement(): Unit = awaitCancellation()

    /**
     * At the swap moment, once no call is in flight: whether the replacement [replacement] made
     * ready is still alive. `waited` says whether it waited for calls to settle; one that ended
     * while it did is dropped, and [replacement] makes another. False stops this swap.
     */
    fun replacementAlive(waited: Boolean): Boolean = true

    /** Whether the connection already ended by itself, as a session the peer closed while unread. */
    val ended: Boolean get() = false
}

/** How a resumed connection came back. */
enum class Resumed {
    /** It still answers: nothing was lost, and it carries on. */
    Kept,

    /** A fresh connection won; this one is gone, and the opener hands out the winner next. */
    Replaced,
}

/**
 * The `/client` upgrade request. It carries no `Origin`: the daemon refuses a
 * request with one, since only a web page sends one.
 */
data class RelayRequest(
    val url: String,
    val timeoutMillis: Long,
)

/**
 * Opens connections; returns once the handshake completed. Cancellation
 * must abort the handshake and release its transport.
 */
fun interface WebSocketOpener {
    suspend fun open(request: RelayRequest): WebSocketConnection

    /**
     * Whether [open] keeps its own deadline. The client then sets none around it; otherwise an
     * open that takes longer than `RelayTiming.connectTimeout` fails. `DirectLink` keeps that
     * deadline on the `wss://` path and none on Iroh, whose dial, pairing included, only QUIC's
     * idle timeout and a cancel end.
     */
    val boundsItsOwnOpens: Boolean get() = false

    /**
     * Whether the [open] in flight must not be replaced by a fresh reconnect: a pairing that waits
     * for the computer's Allow, whose cancel would end the attempt there and close its code. Only
     * the user's Cancel, or a new pairing in its place, ends it; coming back to the app does not.
     */
    val holdsOpening: Boolean get() = false
}

sealed class RelayError(message: String) : Exception(message) {
    class InsecureURL(val url: String) : RelayError("Refusing to connect to $url: River Pilot must be reached over wss://")

    class NotConnected(val call: String, val host: String) :
        RelayError("Not connected to River Pilot; cannot send $call to host $host")

    class ConnectionLost(val call: String, val host: String) :
        RelayError("Lost connection to River Pilot before host $host answered $call")

    class HostError(val call: String, val host: String, val hostMessage: String) :
        RelayError("$call on host $host failed: $hostMessage")

    class ConnectTimedOut(val seconds: Long) : RelayError("Connecting to River Pilot timed out after $seconds seconds")

    class CertificateRejected(val reason: String) : RelayError("River Pilot’s certificate was rejected: $reason")

    /** `why` names which step failed, so a name lookup, a refused connection and a stall read differently. */
    class Unreachable(val why: String) :
        RelayError("Can’t reach River Pilot: $why. Is this phone on its network: the same Wi-Fi, Tailscale or WireGuard?")

    /** An Iroh dial got through to no path, direct or relayed; `why` is the native core's reason. */
    class NoPath(val why: String) : RelayError("Can’t reach River Pilot: $why.")

    class Closed : RelayError("The connection to River Pilot closed")

    /** The other end closed the socket with `code`, saying `reason`. */
    class SocketClosed(val code: Int, val reason: String) :
        RelayError(reason.ifEmpty { "The connection to River Pilot closed ($code)" })
}

sealed interface ConnectionState {
    data object Connecting : ConnectionState

    data object Open : ConnectionState

    data class Offline(val reason: String) : ConnectionState
}

internal sealed interface DecodedPayload {
    data class Event(val event: RuntimeEvent) : DecodedPayload

    data class Warps(val warps: List<Warp>) : DecodedPayload

    data class RepoUrls(val urls: Map<String, String>) : DecodedPayload
}

/** What River Pilot tells the app, in order, on one stream. */
sealed interface RelayUpdate {
    data class State(val state: ConnectionState) : RelayUpdate

    data class Hosts(val hosts: List<HostInfo>) : RelayUpdate

    data class Event(val host: String, val event: String, val payload: JsonElement) : RelayUpdate {
        /** Pre-decoded payload produced off the UI thread while preserving data-class equality. */
        internal var decoded: DecodedPayload? = null
    }
}

/**
 * Timing knobs in milliseconds, shortened by tests. The values are those of
 * the iOS client. None limits a call (see [RelayClient]).
 */
data class RelayTiming(
    val connectTimeout: Long = 15_000,
    val firstBackoff: Long = 500,
    val maxBackoff: Long = 10_000,
    val pingEvery: Long = 20_000,
    val pongTimeout: Long = 10_000,
    val stableConnection: Long = 30_000,
)

/** Transport surface driven by [ThreadStore], [SendOutbox], and [TranscriptReader]. */
interface RelayTransport {
    val url: String
    val updates: ReceiveChannel<RelayUpdate>

    /** Per-host connection state when multiplexing multiple direct pairings; empty on a single relay. */
    val hostConnections: StateFlow<Map<String, ConnectionState>>

    /** The Open marker for the socket(s) currently accepting calls; consumers compare by identity. */
    val openUpdate: RelayUpdate.State?

    suspend fun start()

    suspend fun close()

    suspend fun networkSwitched(): Boolean

    suspend fun reconnectNow(fresh: Boolean = false): Boolean

    suspend fun call(
        host: String,
        name: String,
        args: JsonElement = JsonObject(emptyMap()),
    ): JsonElement

    suspend fun callOn(
        host: String,
        name: String,
        args: JsonElement = JsonObject(emptyMap()),
        on: RelayUpdate.State?,
    ): JsonElement = call(host, name, args)
}

/**
 * The phone's end of `/client`, on a River Pilot daemon (through `DirectLink`).
 * Keeps one socket open with exponential backoff, matches `result`/`error`
 * frames to calls by id, and publishes everything else on `updates`. A call
 * waits for its answer however long the host takes; it fails only when its
 * socket drops, which a socket that stops answering pings does within
 * `pingEvery` and `pongTimeout`.
 *
 * Every field is read and written on `dispatcher`, which must run one task at
 * a time.
 */
class RelayClient(
    override val url: String,
    private val opener: WebSocketOpener,
    private val dispatcher: CoroutineDispatcher,
    private val timing: RelayTiming = RelayTiming(),
    private val now: () -> Long = { System.nanoTime() / 1_000_000 },
    private val jitter: () -> Double = { Random.nextDouble(0.75, 1.25) },
) : RelayTransport {
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    // Keep socket decoding close to the store while its main dispatcher is busy or restoring disk state.
    private val channel = Channel<RelayUpdate>(capacity = UPDATE_CAPACITY)
    override val updates: ReceiveChannel<RelayUpdate> = channel
    override val hostConnections: StateFlow<Map<String, ConnectionState>> = EMPTY_HOST_CONNECTIONS

    private var socket: WebSocketConnection? = null
    private var retirement: Retirement? = null
    private var generation = 0
    private var failures = 0
    private var openedAt: Long? = null
    private var nextId = 1L
    private val pending = mutableMapOf<Long, Pending>()
    private var retry: Job? = null
    private var session: Job? = null
    private var probe: Job? = null
    private var stopped = false
    private var state: ConnectionState = ConnectionState.Connecting
    /** The Open marker for the socket currently accepting calls. Consumers compare it by identity. */
    @Volatile override var openUpdate: RelayUpdate.State? = null
        private set
    private var statePublication: Job? = null
    private var slotsBeforeStateOnly = 0

    /** The open socket whose replacement is ready, waiting for the last call in flight to settle. */
    private var swapping: WebSocketConnection? = null

    /** How the swap [swapping] waits on ends: true once swapped, false when it was stopped. */
    private var swapDone: CompletableDeferred<Boolean>? = null

    /**
     * The swap under way, from the retirement of the socket a ready replacement takes over from
     * until the replacement opens: a call made meanwhile waits for it rather than being turned
     * away. It completes with the replacement's Open, or with null when the client goes offline
     * or stops first, as any disconnect does.
     */
    private var swapped: CompletableDeferred<RelayUpdate.State?>? = null

    private class Pending(
        val host: String,
        val call: String,
        val result: CompletableDeferred<JsonElement>,
    )

    private class Retirement(val socket: WebSocketConnection, val reason: String?) {
        var reconnectWhenDrained = reason == null
    }

    init {
        val scheme = URI(url).scheme
        if (scheme != "wss") throw RelayError.InsecureURL(url)
    }

    override suspend fun start() =
        withContext(dispatcher) {
            if (session == null && retry == null && !stopped) connect()
        }

    /**
     * Stops network I/O on any open or already-retiring socket, drains already-accepted frames onto
     * [updates] so buffered events (such as deletions) reach [ThreadStore], and then closes the
     * client. Safe if the caller is cancelled mid-drain: drain and cleanup still run to completion.
     */
    suspend fun drainAndClose() {
        withContext(NonCancellable) {
            val draining: Job? =
                withContext(dispatcher) {
                    stopped = true
                    retry?.cancel()
                    retry = null
                    swapping = null
                    swapDone = null
                    swapped?.complete(null)
                    swapped = null
                    val open = socket
                    when {
                        open != null -> {
                            retire(open, reason = null, retry = false)
                            retirement?.reconnectWhenDrained = false
                            session
                        }
                        retirement != null -> {
                            // Already retiring (e.g. network switch or failed probe): let its
                            // reader finish draining accepted frames instead of discarding them.
                            retirement?.reconnectWhenDrained = false
                            session
                        }
                        else -> {
                            rejectAll(closed = true)
                            null
                        }
                    }
                }
            draining?.join()
            withContext(dispatcher) {
                socket = null
                openUpdate = null
                val stale = retirement?.socket
                retirement = null
                rejectAll(closed = true)
                stale?.close()
                channel.close()
                scope.cancel()
            }
        }
    }

    override suspend fun close() =
        withContext(dispatcher) {
            stopped = true
            val stale = socket ?: retirement?.socket
            swapping = null
            swapDone = null
            swapped?.complete(null)
            swapped = null
            socket = null
            openUpdate = null
            retirement = null
            rejectAll(closed = true)
            stale?.close()
            channel.close()
            scope.cancel()
        }

    /**
     * The phone switched network (another default network, the same one back after a loss, or a
     * VPN coming or going). A connection that cannot follow it there, a WebSocket, is replaced at
     * once as a fresh connect does; one that follows it, an Iroh session whose endpoint heard the
     * change, is left as it is, with no new connection and no race. With none open, it connects
     * now.
     *
     * Returns whether an open socket was retired.
     */
    override suspend fun networkSwitched(): Boolean =
        withContext(dispatcher) {
            if (stopped) return@withContext false
            if (socket?.followsNetworkChanges == true) return@withContext false
            reconnectNow(fresh = true)
        }

    /**
     * Probes an open socket or reconnects a closed one on foreground and
     * network changes. An opening handshake stays in flight.
     *
     * `fresh` retires an open socket at once. Accepted updates drain before its
     * replacement opens. The app asks for that after time in the background,
     * where the system may have cut the socket without telling it: waiting for
     * a missing pong would show stale state as live for as long as that takes.
     *
     * `fresh`, which is the user coming back to the app, also starts over
     * what the client was doing while the app was away. A handshake in flight
     * is replaced: one begun in the background may be waiting on a name
     * lookup or a route that the system has since restored, and would hold
     * the connection until its timeout. The count of failures is cleared, so
     * an attempt that fails now is retried after the first backoff, not after
     * the longest one the background attempts had reached.
     *
     * Returns whether an open socket was retired.
     */
    override suspend fun reconnectNow(fresh: Boolean): Boolean =
        withContext(dispatcher) {
            if (stopped) return@withContext false
            if (fresh) {
                // A fresh connect (the user paired elsewhere, cancelled or forgot) ends a swap
                // under way: a call waiting on it fails now, as any call does while disconnected,
                // rather than waiting through the next dial.
                swapped?.complete(null)
                swapped = null
            }
            val open = socket
            if (open != null && fresh) {
                if (open.resumable) {
                    // It checks itself, keeping the connection when it still answers.
                    resumeConnection(open)
                    return@withContext false
                }
                retire(open, reason = null)
                return@withContext true
            }
            if (open != null) {
                probeConnection(open, generation)
                return@withContext false
            }
            if (fresh) failures = 0
            retirement?.let {
                retry?.cancel()
                retry = null
                it.reconnectWhenDrained = true
                return@withContext false
            }
            val opening = session
            if (opening != null) {
                if (fresh && !opener.holdsOpening) {
                    generation += 1
                    session = null
                    connect()
                    opening.cancel()
                }
                return@withContext false
            }
            retry?.cancel()
            retry = null
            connect()
            false
        }

    override suspend fun call(
        host: String,
        name: String,
        args: JsonElement,
    ): JsonElement = call(host, name, args, on = null)

    override suspend fun callOn(
        host: String,
        name: String,
        args: JsonElement,
        on: RelayUpdate.State?,
    ): JsonElement = call(host, name, args, on = on)

    internal suspend fun call(
        host: String,
        name: String,
        args: JsonElement,
        on: RelayUpdate.State?,
    ): JsonElement {
        while (true) {
            var swap: CompletableDeferred<RelayUpdate.State?>? = null
            val result =
                withContext(dispatcher) {
                    val open = socket
                    if (open == null || state != ConnectionState.Open || (on != null && on !== openUpdate)) {
                        // The phone is swapping to a ready replacement: a call bound to no
                        // connection waits for it to open instead of being turned away.
                        swap = swapped?.takeIf { on == null } ?: throw RelayError.NotConnected(name, host)
                        return@withContext null
                    }
                    send(open, host, name, args)
                }
            if (result != null) return result.await()
            swap?.await() ?: throw RelayError.NotConnected(name, host)
        }
    }

    /** Sends a call on `open`; its answer completes the result. */
    private fun send(
        open: WebSocketConnection,
        host: String,
        name: String,
        args: JsonElement,
    ): CompletableDeferred<JsonElement> {
        val id = nextId++
        val text = ClientCall(host, id, name, args).json.toString()
        val result = CompletableDeferred<JsonElement>()
        pending[id] = Pending(host, name, result)
        scope.launch {
            try {
                open.send(text)
            } catch (error: CancellationException) {
                throw error
            } catch (_: Exception) {
                expire(id, RelayError.ConnectionLost(name, host))
            }
        }
        return result
    }

    private fun expire(
        id: Long,
        error: RelayError,
    ) {
        val entry = pending.remove(id) ?: return
        entry.result.completeExceptionally(error)
        swapIfIdle()
    }

    private fun rejectAll(closed: Boolean) {
        for (entry in pending.values) {
            entry.result.completeExceptionally(
                if (closed) RelayError.Closed() else RelayError.ConnectionLost(entry.call, entry.host),
            )
        }
        pending.clear()
    }

    private fun publishState(update: RelayUpdate.State): Job? {
        val sent = channel.trySend(update)
        if (sent.isSuccess) {
            // Once a whole FIFO capacity of later states fitted, every earlier data frame has left.
            if (slotsBeforeStateOnly > 0) slotsBeforeStateOnly--
            return null
        }
        if (sent.isClosed) return null
        if (slotsBeforeStateOnly == 0) {
            // A background client can retry without an observer. Only handshake statuses can
            // remain here; retain the boundary that makes an already-open store resync.
            while (channel.tryReceive().isSuccess) continue
            if (update.state == ConnectionState.Open) channel.trySend(RelayUpdate.State(ConnectionState.Connecting))
            channel.trySend(update)
            return null
        }
        return scope.launch(start = CoroutineStart.UNDISPATCHED) { channel.send(update) }
    }

    private suspend fun publishData(update: RelayUpdate) {
        slotsBeforeStateOnly = UPDATE_CAPACITY
        channel.send(update)
    }

    private fun set(next: ConnectionState): Job? {
        if (state != next) {
            state = next
            val update = RelayUpdate.State(next)
            if (next == ConnectionState.Open) openUpdate = update
            statePublication = publishState(update)
            // A swap ends as the replacement opens, or fails as the client goes offline.
            if (next != ConnectionState.Connecting) {
                swapped?.complete(openUpdate.takeIf { next == ConnectionState.Open })
                swapped = null
            }
        }
        return statePublication
    }

    private fun connect() {
        if (stopped) return
        retirement?.let {
            it.reconnectWhenDrained = true
            retry = null
            return
        }
        if (session != null) return
        retry = null
        generation += 1
        val current = generation
        val connecting = set(ConnectionState.Connecting)
        val request = RelayRequest(url, timing.connectTimeout)
        session = scope.launch {
            // The replacement's data cannot overtake the prior connection's final updates.
            connecting?.join()
            run(request, current)
        }
    }

    private suspend fun run(
        request: RelayRequest,
        current: Int,
    ) {
        val connection =
            try {
                if (opener.boundsItsOwnOpens) opener.open(request) else withTimeout(timing.connectTimeout) { opener.open(request) }
            } catch (error: Exception) {
                if (generation != current || stopped || (error is CancellationException && error !is TimeoutCancellationException)) {
                    if (error is CancellationException) throw error
                    return
                }
                session = null
                failures += 1
                set(ConnectionState.Offline(describe(error)))
                // Removed from the River Pilot, or phones turned off there: trying
                // again cannot help until the user acts, which reconnects.
                if (error is DirectRefusal && error.stopsRetrying) return
                scheduleRetry()
                return
            }
        if (generation != current || stopped) {
            connection.close()
            return
        }
        socket = connection
        openedAt = now()
        val open = set(ConnectionState.Open)
        val pinger =
            if (connection.keepsItselfAlive) {
                null
            } else {
                scope.launch {
                    while (isActive) {
                        delay(timing.pingEvery)
                        if (socket !== connection) return@launch
                        probeConnection(connection, current).join()
                    }
                }
            }
        // A connection this phone moves to, when one gets ready: swapped to once no call is in flight.
        // One that ended before then is not swapped to, and the move makes another.
        val mover =
            scope.launch {
                while (true) {
                    try {
                        connection.replacement()
                    } catch (error: Exception) {
                        if (error is CancellationException) throw error
                        return@launch
                    }
                    val done = CompletableDeferred<Boolean>()
                    swapWhenIdle(connection, done)
                    if (done.await()) return@launch
                }
            }
        try {
            open?.join()
            while (true) {
                val text =
                    try {
                        connection.receive()
                    } catch (error: Exception) {
                        currentCoroutineContext().ensureActive()
                        if (socket === connection) {
                            if (error is DirectRefusal && error.redialsAtOnce) {
                                // The River Pilot is restarting or updating: dial again as soon as this socket
                                // has drained, with no backoff and no failure counted.
                                retire(connection, reason = null)
                            } else {
                                // Removed, or phones turned off, after this phone was admitted.
                                val retry = !(error is DirectRefusal && error.stopsRetrying)
                                retire(connection, describe(error), retry)
                            }
                        }
                        return
                    }
                receive(text)
            }
        } finally {
            pinger?.cancel()
            mover.cancel()
            val retiring = retirement
            if (retiring?.socket === connection) {
                connection.close()
                retirement = null
                session = null
                retiring.reason?.let { set(ConnectionState.Offline(it)) }
                if (retiring.reconnectWhenDrained) connect()
            }
        }
    }

    /** The resumption of the open connection under way, if any; a second one joins it. */
    private var resuming: Job? = null

    /**
     * After time away, a connection that can check itself does: it carries on when it still
     * answers, and gives way to a fresh one that won the race, with no backoff and no failure
     * counted, as a restart does. When neither got through, it is replaced as a failure.
     */
    private fun resumeConnection(connection: WebSocketConnection) {
        if (resuming?.isActive == true) return
        resuming =
            scope.launch {
                val outcome =
                    try {
                        connection.resume()
                    } catch (error: Exception) {
                        if (error is CancellationException && error !is TimeoutCancellationException) throw error
                        if (socket === connection) retire(connection, describe(error), retry = !(error is DirectRefusal && error.stopsRetrying))
                        return@launch
                    }
                if (outcome == Resumed.Replaced && socket === connection) retire(connection, reason = null)
            }
    }

    /** `connection` has a replacement ready: swap now if no call is in flight, else once the last settles. */
    private fun swapWhenIdle(
        connection: WebSocketConnection,
        done: CompletableDeferred<Boolean>,
    ) {
        if (socket !== connection) return
        // One that had already ended when it was ready counts as Iroh failing, whether or not a
        // call is in flight; only one that ends while it waits for them is dropped and made again.
        if (pending.isNotEmpty() && !connection.replacementAlive(waited = false)) {
            done.complete(false)
            return
        }
        swapping = connection
        swapDone = done
        swapIfIdle(waited = false)
    }

    /**
     * Swaps the socket whose replacement is ready, once no call is in flight: it retires with
     * nothing to fail, and the opener hands out the replacement at once. Calls keep coming on it
     * meanwhile; while one is always in flight it stays.
     */
    private fun swapIfIdle(waited: Boolean = true) {
        val moving = swapping ?: return
        if (pending.isNotEmpty()) return
        val done = swapDone
        swapping = null
        swapDone = null
        if (socket !== moving) return
        // Never onto a replacement that ended while it was ready (`replacementAlive`).
        if (!moving.replacementAlive(waited)) {
            done?.complete(false)
            return
        }
        if (swapped == null) swapped = CompletableDeferred()
        retire(moving, reason = null)
        done?.complete(true)
    }

    private fun probeConnection(
        connection: WebSocketConnection,
        current: Int,
    ): Job {
        probe?.let { return it }
        val job =
            scope.launch {
                try {
                    if (connection.keepsItselfAlive) connection.ping() else withTimeout(timing.pongTimeout) { connection.ping() }
                } catch (error: Exception) {
                    if (error is CancellationException && error !is TimeoutCancellationException) throw error
                    if (socket === connection) {
                        if (error is DirectRefusal) {
                            // The close reached the ping first: it is the same refusal.
                            retire(connection, describe(error), retry = !error.stopsRetrying)
                        } else {
                            retire(connection, "River Pilot stopped answering pings")
                        }
                    }
                }
                if (generation == current) probe = null
            }
        // A probe that finished before `launch` returned has already cleared itself.
        if (job.isActive) probe = job
        return job
    }

    /** The existing reader keeps sole ownership of the sealed FIFO until receive() reaches its end. */
    private fun retire(
        connection: WebSocketConnection,
        reason: String?,
        retry: Boolean = true,
    ) {
        retirement = Retirement(connection, reason)
        if (swapping === connection) {
            swapping = null
            swapDone = null
        }
        socket = null
        openUpdate = null
        val probing = probe
        probe = null
        val opened = openedAt
        openedAt = null
        if (reason != null) {
            if (opened != null && now() - opened >= timing.stableConnection) failures = 0
            failures += 1
            if (retry) scheduleRetry()
        }
        probing?.cancel()
        // Results still queued on the retired socket cannot acknowledge a replacement's calls.
        rejectAll(closed = false)
        connection.seal()
    }

    private fun scheduleRetry() {
        val exponent = min(max(failures - 1, 0), 10)
        val base = min(timing.maxBackoff, timing.firstBackoff * (1L shl exponent))
        val wait = min(timing.maxBackoff, (base * jitter()).toLong())
        val current = generation
        retry =
            scope.launch {
                delay(wait)
                if (generation == current && !stopped) connect()
            }
    }

    private suspend fun receive(text: String) {
        val frame =
            try {
                RelayToClient.parse(text)
            } catch (_: Exception) {
                return
            }
        when (frame) {
            is RelayToClient.Hosts -> publishData(RelayUpdate.Hosts(frame.hosts))
            is RelayToClient.Event -> {
                val update = RelayUpdate.Event(frame.host, frame.event, frame.payload)
                update.decoded =
                    when (frame.event) {
                        "river-pilot-event" -> runCatching { DecodedPayload.Event(frame.payload.decode()) }.getOrNull()
                        "river-pilot-warps" -> runCatching { DecodedPayload.Warps(frame.payload.decode()) }.getOrNull()
                        "river-pilot-repo-urls" -> runCatching { DecodedPayload.RepoUrls(frame.payload.decode()) }.getOrNull()
                        else -> null
                    }
                publishData(update)
            }
            is RelayToClient.Result -> {
                val entry = pending.remove(frame.id) ?: return
                entry.result.complete(frame.result)
                swapIfIdle()
            }
            is RelayToClient.Error -> {
                val entry = pending.remove(frame.id) ?: return
                entry.result.completeExceptionally(RelayError.HostError(entry.call, entry.host, frame.error))
                swapIfIdle()
            }
        }
    }

    private fun describe(error: Exception): String =
        when (error) {
            is TimeoutCancellationException -> RelayError.ConnectTimedOut(timing.connectTimeout / 1000).message
            else -> error.message
        } ?: error.toString()

    private companion object {
        // Decoded updates waiting for the store. While it is full the client stops reading the
        // socket until the store takes one, so no update is dropped or refused.
        const val UPDATE_CAPACITY = 8
        val EMPTY_HOST_CONNECTIONS: StateFlow<Map<String, ConnectionState>> = MutableStateFlow(emptyMap())
    }
}
