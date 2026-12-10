package ai.river.pilot

import ai.river.pilot.kit.NetworkChange
import ai.river.pilot.kit.NetworkMonitor
import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities

/** The default network's changes, from `ConnectivityManager`. */
class ConnectivityNetworkMonitor(private val context: Context) : NetworkMonitor {
    private var registered: ConnectivityManager.NetworkCallback? = null

    override fun start(changed: (NetworkChange) -> Unit) {
        stop()
        val callback =
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) =
                    changed(NetworkChange.Available(network))

                override fun onLost(network: Network) = changed(NetworkChange.Lost(network))

                override fun onCapabilitiesChanged(
                    network: Network,
                    capabilities: NetworkCapabilities,
                ) =
                    changed(
                        NetworkChange.CapabilitiesChanged(
                            network,
                            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
                        )
                    )

                override fun onLinkPropertiesChanged(
                    network: Network,
                    linkProperties: LinkProperties,
                ) = changed(NetworkChange.PropertiesChanged(network))
            }
        context
            .getSystemService(ConnectivityManager::class.java)
            .registerDefaultNetworkCallback(callback)
        registered = callback
    }

    override fun stop() {
        val callback = registered ?: return
        registered = null
        runCatching {
            context
                .getSystemService(ConnectivityManager::class.java)
                .unregisterNetworkCallback(callback)
        }
    }
}
