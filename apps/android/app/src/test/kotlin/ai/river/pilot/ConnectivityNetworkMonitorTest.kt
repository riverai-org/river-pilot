package ai.river.pilot

import ai.river.pilot.kit.NetworkChange
import android.app.Application
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowNetworkCapabilities

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class ConnectivityNetworkMonitorTest {
    @Test
    fun reportsDefaultNetworkCallbacksAndUnregistersOnStop() {
        val app = RuntimeEnvironment.getApplication()
        val manager = app.getSystemService(ConnectivityManager::class.java)
        val shadowManager = shadowOf(manager)
        val monitor = ConnectivityNetworkMonitor(app)
        val events = mutableListOf<NetworkChange>()

        monitor.start { events.add(it) }
        val callback = shadowManager.networkCallbacks.single()
        val network: Network = checkNotNull(manager.activeNetwork)

        callback.onAvailable(network)
        val wifiCaps =
            ShadowNetworkCapabilities.newInstance().also {
                shadowOf(it).addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            }
        callback.onCapabilitiesChanged(network, wifiCaps)
        val vpnCaps =
            ShadowNetworkCapabilities.newInstance().also {
                shadowOf(it).addTransportType(NetworkCapabilities.TRANSPORT_VPN)
            }
        callback.onCapabilitiesChanged(network, vpnCaps)
        callback.onLinkPropertiesChanged(network, LinkProperties())
        callback.onLost(network)

        assertEquals(
            listOf(
                NetworkChange.Available(network),
                NetworkChange.CapabilitiesChanged(network, vpn = false),
                NetworkChange.CapabilitiesChanged(network, vpn = true),
                NetworkChange.PropertiesChanged(network),
                NetworkChange.Lost(network),
            ),
            events,
        )

        monitor.stop()
        assertTrue(shadowManager.networkCallbacks.isEmpty())
        // Stopping twice is a safe no-op.
        monitor.stop()
    }
}
