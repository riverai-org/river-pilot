package ai.river.pilot.kit

import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Where the pairings this phone is still removing itself from are kept, across launches. */
interface RemovalMarks {
    fun load(): List<DirectPairing>

    fun save(marks: List<DirectPairing>)
}

/**
 * The River Pilot instances this phone forgot but could not tell: each keeps a `removing` mark until the River Pilot
 * hears `unpair` (or already forgot the phone), so the River Pilot's list of phones never keeps one that
 * is gone. The user sees each as gone from the moment they forget it.
 *
 * It tries on events alone, with no timer or loop of its own: each [attempt] (the app's launch, its
 * coming to the front, a network change, the Forget itself) dials each marked River Pilot once with the
 * phone's key alone and asks it to unpair, one at a time. An event while a try is under way adds
 * nothing. A River Pilot that answers, or that refuses the phone as removed (4001), is done: the mark
 * goes and [removed] deletes the pairing's transport key. Anything else leaves the mark for the
 * next event. The device key is never deleted.
 */
class PendingRemovals(
    private val marks: RemovalMarks,
    private val scope: CoroutineScope,
    /**
     * One key-only dial to the pairing's River Pilot, then `unpair`: true when it no longer holds this
     * phone.
     */
    private val unpair: suspend (DirectPairing) -> Boolean,
    /** Called once a pairing's removal is done, to delete its transport key; on no lock. */
    private val removed: (DirectPairing) -> Unit,
) {
    private val lock = Any()
    private val trying = AtomicBoolean(false)

    /** The try under way, and the pairing it is on. */
    private var current: Pair<DirectPairing, Job>? = null

    /** Every pairing still marked, in the order it was forgotten. */
    fun pending(): List<DirectPairing> = synchronized(lock) { marks.load() }

    /**
     * Marks `pairing` as removing, before anything else of it is forgotten: the mark is saved
     * first.
     */
    fun mark(pairing: DirectPairing) {
        synchronized(lock) {
            marks.save(marks.load().filterNot { it.sameRiverPilotAs(pairing) } + pairing)
        }
    }

    /**
     * A new pairing with the same River Pilot as a marked one wins: the mark goes, unsent, and a try on
     * it under way is cancelled, so it cannot unpair the new pairing. The new pairing keeps the
     * transport key. A mark for another River Pilot stays. Returns the cancelled try, if any, for [clear]
     * to wait for.
     */
    fun drop(sameRiverPilotAs: (DirectPairing) -> Boolean): Job? {
        val cancelled =
            synchronized(lock) {
                val all = marks.load()
                if (all.any(sameRiverPilotAs)) marks.save(all.filterNot(sameRiverPilotAs))
                current?.takeIf { (pairing, _) -> sameRiverPilotAs(pairing) }?.second
            }
        cancelled?.cancel()
        return cancelled
    }

    /**
     * [drop], then waits until the cancelled try has ended and closed its connection: a new
     * pairing's first dial goes only after it, so an `unpair` from the old try cannot reach the
     * River Pilot after the new pairing (both are signed by the same device key).
     */
    suspend fun clear(sameRiverPilotAs: (DirectPairing) -> Boolean) {
        drop(sameRiverPilotAs)?.join()
    }

    /** One try at each marked River Pilot, unless a try is under way. */
    fun attempt() {
        if (pending().isEmpty() || !trying.compareAndSet(false, true)) return
        scope.launch {
            try {
                for (pairing in pending()) tryOne(pairing)
            } finally {
                trying.set(false)
            }
        }
    }

    private suspend fun tryOne(pairing: DirectPairing) {
        val job =
            synchronized(lock) {
                // Dropped since this try began: a new pairing with that River Pilot won.
                if (marks.load().none { it == pairing }) return
                scope
                    .launch(start = CoroutineStart.LAZY) { finish(pairing, tell(pairing)) }
                    .also { current = pairing to it }
            }
        try {
            job.join()
        } finally {
            synchronized(lock) { if (current?.second === job) current = null }
        }
    }

    /**
     * Whether the River Pilot no longer holds this phone; a failure of the try is a no, for the next
     * event.
     */
    private suspend fun tell(pairing: DirectPairing): Boolean =
        try {
            unpair(pairing)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            false
        }

    private fun finish(pairing: DirectPairing, done: Boolean) {
        if (!done) return
        val forgotten =
            synchronized(lock) {
                val all = marks.load()
                // Dropped meanwhile: the new pairing owns the transport key now.
                if (all.none { it == pairing }) return@synchronized false
                marks.save(all.filterNot { it == pairing })
                true
            }
        if (forgotten) removed(pairing)
    }
}

/**
 * Whether this pairing and `other` are with the same River Pilot: its id, its Iroh endpoint, or its
 * certificate's pin.
 */
fun DirectPairing.sameRiverPilotAs(other: DirectPairing): Boolean =
    hostId == other.hostId ||
        (iroh != null && iroh.endpointId == other.iroh?.endpointId) ||
        samePin(pinned, other.pinned)

/** Whether `link` pairs with the same River Pilot as this pairing. */
fun DirectPairing.sameRiverPilotAs(link: PairingLink): Boolean =
    hostId == link.host ||
        (iroh != null && iroh.endpointId == (link.address as? RiverPilotAddress.Iroh)?.endpointId) ||
        samePin(pinned, link.address as? RiverPilotAddress.Pinned)

private fun samePin(a: RiverPilotAddress.Pinned?, b: RiverPilotAddress.Pinned?): Boolean =
    a != null && b != null && a.pin.contentEquals(b.pin)

/**
 * One key-only dial to `pairing`'s River Pilot, through `routes`, then `unpair`. True when the River Pilot
 * answered, or refused this phone as removed (4001): either way it no longer holds it. A failure to
 * connect, any other refusal, or a dropped call is false. The connection ends either way, and is
 * never dialled again: the client is closed at its first answer.
 */
suspend fun unpairOnce(
    pairing: DirectPairing,
    routes: (RiverPilotAddress) -> DirectRoute,
    dispatcher: CoroutineDispatcher,
    timing: RelayTiming = RelayTiming(),
): Boolean {
    val forgotten = CompletableDeferred<Unit>()
    val link =
        // Iroh first when moved, and the pinned `wss://` path when Iroh cannot get through; never a
        // move.
        DirectLink(pairing, routes, moves = false) { event ->
            if (event is DirectLink.Event.Removed) forgotten.complete(Unit)
        }
    // `DirectLink` connects to the pairing's own address; this one is never dialled.
    val relay = RelayClient("wss://removing.invalid/client", link, dispatcher, timing)
    try {
        relay.start()
        // The first answer: open, or why not. A refusal as removed has already said so.
        while (true) {
            val update = relay.updates.receive()
            if (update !is RelayUpdate.State) continue
            when (update.state) {
                ConnectionState.Open -> break
                is ConnectionState.Offline -> return forgotten.isCompleted
                else -> continue
            }
        }
        val answered =
            try {
                relay.call(pairing.hostId, "unpair")
                true
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                false
            }
        // The River Pilot closes the connection with 4001 as it removes the phone, perhaps before its
        // answer.
        return answered || forgotten.isCompleted
    } finally {
        // Also when the try is cancelled, as a new pairing with this River Pilot does: the dial ends.
        withContext(NonCancellable) { relay.close() }
    }
}

/**
 * The Iroh endpoint whose transport key `event` ends, now that `now` is the pairing in use: that of
 * a pairing its River Pilot removed (4001), unless the phone uses that River Pilot again.
 */
fun transportKeyEndedBy(event: DirectLink.Event, now: DirectPairing?): String? {
    val ended = (event as? DirectLink.Event.Removed)?.pairing?.iroh?.endpointId ?: return null
    return ended.takeIf { it != now?.iroh?.endpointId }
}
