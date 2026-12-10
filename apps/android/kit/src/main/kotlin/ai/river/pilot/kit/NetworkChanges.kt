package ai.river.pilot.kit

import java.util.concurrent.CopyOnWriteArrayList

/**
 * What the system says the phone's default network did. `network` names the network, as the
 * platform's own handle for it (`android.net.Network`), compared by equality.
 */
sealed interface NetworkChange {
    /** A network became the default: the one the app started on, or another after a switch. */
    data class Available(val network: Any) : NetworkChange

    /** A network went away. */
    data class Lost(val network: Any) : NetworkChange

    /** A network's capabilities changed; `vpn` says whether it now runs over a VPN. */
    data class CapabilitiesChanged(val network: Any, val vpn: Boolean) : NetworkChange

    /** A network's addresses, routes or DNS servers changed. */
    data class PropertiesChanged(val network: Any) : NetworkChange
}

/** The phone's network changes as the platform reports them; `ConnectivityManager` in the app. */
fun interface NetworkMonitor {
    /** Reports each change of the default network to `changed`, on any thread, from now on. */
    fun start(changed: (NetworkChange) -> Unit)

    /** Stops reporting changes and releases any platform registration. */
    fun stop() {}
}

/**
 * What the app does with each network change.
 *
 * A WebSocket cannot follow the phone to another network, so a switch reconnects: another default
 * network, the same one back after it was lost, or a VPN coming or going over it. The network the
 * app started on reconnects nothing, nor does a network coming back that was never lost, nor a
 * change of a network that is not the default; and nothing reconnects while connecting waits for
 * the user (`suspended`). `reconnect` decides what a switch replaces: a WebSocket, never an Iroh
 * session (`RelayClient.networkSwitched`).
 *
 * An Iroh endpoint follows the phone itself: it is told of every change worth telling (a network
 * coming or going, its addresses changing, a VPN coming or going; not the capability updates a
 * network sends all the time), which costs nothing when nothing changed, and keeps its connection.
 * Subscribers (the link, pending removals) hear the same changes.
 *
 * Not thread-safe: the app calls it on its main thread.
 */
class NetworkFollower(private val reconnect: () -> Unit) {
    private val listeners = CopyOnWriteArrayList<() -> Unit>()
    private val endpoints = CopyOnWriteArrayList<() -> Unit>()

    /** The default network, once the platform named one; null after it was lost. */
    private var active: Any? = null

    /** Whether the default network runs over a VPN, once its capabilities said. */
    private var vpn: Boolean? = null

    /** The default network was lost, and no other has replaced it yet. */
    private var lost = false

    /** Tells `listener` of every change from now on; the returned function stops that. */
    fun subscribe(listener: () -> Unit): () -> Unit {
        listeners.add(listener)
        return { listeners.remove(listener) }
    }

    /**
     * Tells `endpoint` of every change, and of each return of the app to the front, from now on:
     * what an Iroh endpoint needs, whose paths may have gone stale while the app was away. Every
     * endpoint hears it, one whose pairing waits for Allow included. The returned function stops
     * that.
     */
    fun subscribeEndpoint(endpoint: () -> Unit): () -> Unit {
        endpoints.add(endpoint)
        return { endpoints.remove(endpoint) }
    }

    /** The app came back to the front: the endpoints check their paths; nothing reconnects. */
    fun foregrounded() {
        for (endpoint in endpoints) endpoint()
    }

    fun changed(change: NetworkChange, suspended: Boolean) {
        val switched: Boolean
        when (change) {
            is NetworkChange.Available -> {
                val previous = active
                active = change.network
                if (previous != change.network) vpn = null
                // The first one only reports the network the app started on; the same one again,
                // never lost meanwhile, is no switch.
                switched = !(previous == null && !lost) && !(previous == change.network && !lost)
                if (switched) lost = false
            }
            is NetworkChange.Lost -> {
                if (active == change.network) {
                    active = null
                    vpn = null
                    lost = true
                }
                switched = false
            }
            is NetworkChange.CapabilitiesChanged -> {
                // Another network's capabilities are not the phone's path.
                val current = active
                if (current != null && current != change.network) return
                val previous = vpn
                vpn = change.vpn
                // Only a VPN coming or going matters; any other capability update is noise.
                if (previous == null || previous == change.vpn) return
                switched = true
            }
            is NetworkChange.PropertiesChanged -> switched = false
        }
        for (endpoint in endpoints) endpoint()
        for (listener in listeners) listener()
        if (switched && !suspended) reconnect()
    }
}
