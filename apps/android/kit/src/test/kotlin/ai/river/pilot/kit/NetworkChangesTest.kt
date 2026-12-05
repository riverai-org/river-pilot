package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals

class NetworkChangesTest {
    private val wifi = "wifi"
    private val cell = "cell"

    @Test
    fun aSwitchToAnotherNetworkReconnectsButTheFirstOneDoesNot() {
        var reconnects = 0
        val follower = NetworkFollower { reconnects += 1 }
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        assertEquals(0, reconnects, "the network the app started on")
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = false), suspended = false)
        follower.changed(NetworkChange.PropertiesChanged(wifi), suspended = false)
        assertEquals(0, reconnects, "its capabilities and addresses are no switch")
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        assertEquals(0, reconnects, "the same network again, never lost meanwhile")
        follower.changed(NetworkChange.Available(cell), suspended = false)
        assertEquals(1, reconnects, "another network")
        follower.changed(NetworkChange.Available(wifi), suspended = true)
        assertEquals(1, reconnects, "connecting waits for the user, not the network")
    }

    @Test
    fun theSameNetworkBackAfterItWasLostReconnects() {
        var reconnects = 0
        val follower = NetworkFollower { reconnects += 1 }
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        follower.changed(NetworkChange.Lost(cell), suspended = false)
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        assertEquals(0, reconnects, "another network lost is not this one")
        follower.changed(NetworkChange.Lost(wifi), suspended = false)
        assertEquals(0, reconnects, "a loss alone reconnects nothing")
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        assertEquals(1, reconnects, "back after the loss: a socket from before may be half open")
    }

    @Test
    fun aVpnComingOrGoingOverTheSameNetworkReconnects() {
        var reconnects = 0
        val follower = NetworkFollower { reconnects += 1 }
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = false), suspended = false)
        assertEquals(0, reconnects, "the first word on the network's VPN")
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = true), suspended = false)
        assertEquals(1, reconnects, "a VPN came up")
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = true), suspended = false)
        assertEquals(1, reconnects, "any other capability update is noise")
        follower.changed(NetworkChange.CapabilitiesChanged(cell, vpn = false), suspended = false)
        assertEquals(1, reconnects, "another network's capabilities are not the phone's path")
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = false), suspended = false)
        assertEquals(2, reconnects, "the VPN went")
    }

    @Test
    fun aSwitchOntoANetworkThatRunsOverAVpnReconnectsOnce() {
        var reconnects = 0
        val follower = NetworkFollower { reconnects += 1 }
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        follower.changed(NetworkChange.CapabilitiesChanged(wifi, vpn = false), suspended = false)
        // Wi-Fi drops; the new default network runs over an always-on VPN.
        follower.changed(NetworkChange.Available(cell), suspended = false)
        follower.changed(NetworkChange.CapabilitiesChanged(cell, vpn = true), suspended = false)
        assertEquals(
            1,
            reconnects,
            "the new network is the switch; its VPN is its first word, not a second switch",
        )
    }

    @Test
    fun everyChangeWorthTellingReachesTheSubscribersUntilTheyStop() {
        val follower = NetworkFollower {}
        val heard = mutableListOf<String>()
        val stop = follower.subscribe { heard.add("link") }
        for (change in
            listOf(
                NetworkChange.Available(wifi),
                NetworkChange.PropertiesChanged(wifi),
                NetworkChange.Lost(wifi),
            )) follower.changed(change, suspended = true)
        assertEquals(
            List(3) { "link" },
            heard,
            "the first network, new addresses and a loss alike, even while suspended",
        )
        follower.changed(NetworkChange.Available(cell), suspended = true)
        follower.changed(NetworkChange.CapabilitiesChanged(cell, vpn = false), suspended = true)
        assertEquals(4, heard.size, "a capability update that changes no VPN is not told")
        stop()
        follower.changed(NetworkChange.Available(wifi), suspended = false)
        assertEquals(4, heard.size)
    }

    @Test
    fun everyEndpointHearsEveryChangeAndEachReturnToTheFront() {
        var reconnects = 0
        val follower = NetworkFollower { reconnects += 1 }
        val heard = mutableListOf<String>()
        follower.subscribe { heard.add("link") }
        val stop = follower.subscribeEndpoint { heard.add("endpoint") }
        follower.foregrounded()
        assertEquals(
            listOf("endpoint"),
            heard,
            "back at the front: the endpoints check their paths",
        )
        assertEquals(0, reconnects, "and nothing reconnects")
        follower.changed(NetworkChange.PropertiesChanged(wifi), suspended = false)
        assertEquals(listOf("endpoint", "endpoint", "link"), heard, "a change reaches both")
        stop()
        follower.foregrounded()
        assertEquals(3, heard.size)
    }
}
