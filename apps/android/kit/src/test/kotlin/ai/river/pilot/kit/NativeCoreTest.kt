package ai.river.pilot.kit

import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import uniffi.river_pilot_mobile_ffi.DaemonAddress
import uniffi.river_pilot_mobile_ffi.DeviceInfo
import uniffi.river_pilot_mobile_ffi.DeviceSigner
import uniffi.river_pilot_mobile_ffi.EndpointConfig
import uniffi.river_pilot_mobile_ffi.Lookup as CoreLookup
import uniffi.river_pilot_mobile_ffi.PhoneClient
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.Platform
import uniffi.river_pilot_mobile_ffi.newTransportSecret
import uniffi.river_pilot_mobile_ffi.parsePairingLink

/**
 * river-pilot-mobile-ffi itself, built for this computer, through the generated binding and JNA, as the
 * app reaches it: an endpoint's life, one endpoint per transport key, a cancelled dial, a dial that
 * cannot get through, and the links the kit reads with it. No River Pilot answers here; the waits are the
 * tests' own, generous, against a hang.
 */
class NativeCoreTest {
    private val device = DeviceInfo(Platform.ANDROID, "Pixel 9", "Android 16", "test")
    private val config = EndpointConfig(portMapping = false)

    /** The device key as the core asks for it, counting signatures. */
    private class Counting(private val key: DeviceKey = SoftwareDeviceKey()) : DeviceSigner {
        val signs = AtomicInteger()

        override fun publicKey(): ByteArray = key.publicKey

        override fun sign(message: ByteArray): ByteArray {
            signs.incrementAndGet()
            return key.sign(message)
        }
    }

    private fun client(
        secret: ByteArray = newTransportSecret(),
        signer: DeviceSigner = Counting(),
    ) = PhoneClient(secret, signer, device, config)

    @Test
    fun anEndpointStartsFromATransportKeyAndEndsWhenShutDown() =
        runBlocking<Unit> {
            val secret = newTransportSecret()
            assertEquals(32, secret.size)
            assertTrue(secret.any { it != 0.toByte() })
            val endpoint = client(secret)
            try {
                val id = endpoint.transportId()
                assertTrue(id.isNotEmpty())
                assertEquals(id, endpoint.diagnostics().transportId)
                endpoint.networkChange()
                endpoint.shutdown()
                withTimeout(WAIT) { endpoint.closed() }
                endpoint.shutdown()
            } finally {
                endpoint.close()
            }
        }

    @Test
    fun aSecondEndpointWithTheSameTransportKeyClosesTheFirst() =
        runBlocking<Unit> {
            val secret = newTransportSecret()
            val first = client(secret.copyOf())
            val second = client(secret.copyOf())
            try {
                withTimeout(WAIT) { first.closed() }
                assertEquals(first.transportId(), second.transportId())
            } finally {
                second.shutdown()
                first.close()
                second.close()
            }
        }

    @Test
    fun aDialCancelledEndsAsCancelledAndSaysNoHello() =
        runBlocking<Unit> {
            val signer = Counting()
            val endpoint = client(signer = signer)
            // Somewhere that would answer slowly or never: another phone's endpoint, on the
            // loopback.
            val elsewhere = client()
            try {
                val dial =
                    endpoint.connect(
                        DaemonAddress(
                            elsewhere.transportId(),
                            emptyList(),
                            CoreLookup.None,
                            listOf("127.0.0.1:9"),
                        ),
                        null,
                    )
                dial.cancel()
                assertFailsWith<PhoneException.Cancelled> { withTimeout(WAIT) { dial.next() } }
                dial.cancel()
                dial.close()
                assertEquals(0, signer.signs.get(), "no hello is signed after the cancel returned")
            } finally {
                endpoint.shutdown()
                elsewhere.shutdown()
                endpoint.close()
                elsewhere.close()
            }
        }

    @Test
    fun aRiverPilotWithNoAddressToTryIsUnreachableThroughTheRoute() =
        runBlocking<Unit> {
            val endpoint = client()
            val elsewhere = client()
            try {
                val route =
                    IrohRoute(
                        RiverPilotAddress.Iroh(
                            elsewhere.transportId(),
                            emptyList(),
                            Lookup.None,
                            emptyList(),
                        ),
                        { endpoint },
                    ) {}
                val failure =
                    assertFailsWith<Exception> {
                        withTimeout(WAIT) {
                            route.admit(RelayRequest("wss://river-pilot.invalid/client", 0), null) {}
                        }
                    }
                assertIs<RelayError.NoPath>(
                    failure,
                    "unreachable: the pinned wss:// path, if any, is next",
                )
            } finally {
                endpoint.shutdown()
                elsewhere.shutdown()
                endpoint.close()
                elsewhere.close()
            }
        }

    @Test
    fun theKitReadsBothVersionsOfALinkWithTheCore() =
        runBlocking<Unit> {
            val pin = ByteArray(32) { it.toByte() }
            val code = ByteArray(32) { 3 }.base64Url()
            fun v1(url: String) =
                "river-pilot://pair?v=1&url=${java.net.URLEncoder.encode(url, "UTF-8")}&pin=${pin.base64Url()}&code=$code&host=h1&name=Ada%27s%20Mac"
            val first = PairingLink.parse(v1("wss://ada-mac.example:8722/client"))
            assertEquals(
                RiverPilotAddress.Pinned("wss://ada-mac.example:8722/client", pin),
                first.address,
            )
            assertEquals(code, first.code)
            assertEquals("h1", first.host)
            assertEquals("Ada's Mac", first.name)
            // A River Pilot whose phone address is a name with an underscore writes this link; the
            // kit's own reader refused it.
            assertEquals(
                RiverPilotAddress.Pinned("wss://my_box.local:8722/client", pin),
                PairingLink.parse(v1("wss://my_box.local:8722/client")).address,
            )

            val computer = client()
            try {
                val node = computer.transportId()
                val second =
                    PairingLink.parse(
                        "river-pilot://pair?v=2&node=$node&relay=https%3A%2F%2Frelay.example%2F&addr=192.168.1.20%3A8722&lookup=public&code=$code&host=h1&name=Ada%27s%20Mac"
                    )
                assertEquals(
                    RiverPilotAddress.Iroh(
                        node,
                        listOf("https://relay.example/"),
                        Lookup.Public,
                        listOf("192.168.1.20:8722"),
                    ),
                    second.address,
                )
                assertEquals(code, second.code)
                assertEquals("h1", second.host)
                assertEquals("Ada's Mac", second.name)
                assertFalse(second.toString().contains(code), "a logged link leaves the code out")
            } finally {
                computer.shutdown()
                computer.close()
            }
            assertFailsWith<PhoneException.InvalidInput> { parsePairingLink("river-pilot://pair?v=9") }
        }

    private companion object {
        /** The tests' own bound on a hang, far above what any step needs. */
        const val WAIT = 30_000L
    }
}
