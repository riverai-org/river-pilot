package ai.river.pilot.kit

import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import java.io.IOException
import java.security.KeyFactory
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec
import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A daemon's end of one socket: sends `incoming`, then holds or ends as `ending` says. */
private class DaemonSocket(
    incoming: List<String>,
    private val ending: Exception? = null,
) : WebSocketConnection {
    private val frames = Channel<String>(Channel.UNLIMITED)
    val sent = ArrayList<String>()
    var closed = false
    var sealed = false

    init {
        incoming.forEach { frames.trySend(it) }
        if (ending != null) frames.close(ending)
    }

    override suspend fun send(text: String) {
        sent.add(text)
    }

    /** What `ping` throws, as a socket the River Pilot closed does. */
    var pingFailure: Exception? = null

    /** A frame the River Pilot sends now, after the ones it started with. */
    fun deliver(frame: String) {
        frames.trySend(frame)
    }

    override suspend fun receive(): String = frames.receive()

    override suspend fun ping() {
        pingFailure?.let { throw it }
    }

    override fun seal() {
        sealed = true
        frames.close(IOException("sealed"))
    }

    override fun close() {
        closed = true
        frames.close(IOException("closed"))
    }
}

private fun verify(
    publicKey: ByteArray,
    signature: ByteArray,
    message: ByteArray,
): Boolean {
    val parameters = AlgorithmParameters.getInstance("EC").apply { init(ECGenParameterSpec("secp256r1")) }
    val spec = parameters.getParameterSpec(ECParameterSpec::class.java)
    val point = ECPoint(BigInteger(1, publicKey.copyOfRange(1, 33)), BigInteger(1, publicKey.copyOfRange(33, 65)))
    val key = KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(point, spec)) as ECPublicKey
    return Signature.getInstance("SHA256withECDSA").run {
        initVerify(key)
        update(message)
        verify(signature)
    }
}

private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it) }

private fun RelayClient.states(): List<ConnectionState> =
    generateSequence { updates.tryReceive().getOrNull() }.filterIsInstance<RelayUpdate.State>().map { it.state }.toList()

class DirectTest {
    private val fixture = Fixtures.json("direct.json").jsonObject

    private fun text(key: String) = fixture.getValue(key).toString()

    private fun welcome(pairing: DirectPairing): String =
        """{"type":"welcome","device":"${pairing.device}","host":{"id":"${pairing.hostId}","name":"${pairing.hostName}","protocol":1,"version":"0.1.0"}}"""

    private fun bytes(key: String) = fixture.getValue(key).jsonPrimitive.content.fromBase64Url()!!

    private val request = RelayRequest("wss://ada-mac.tail1234.ts.net:8722/client", 5_000)

    @Test
    fun theRustFixtureDecodesAndItsSignatureVerifies() {
        val nonce = bytes("nonce")
        val pin = bytes("pin")
        assertEquals(fixture.getValue("signedMessage").jsonPrimitive.content, hex(Direct.signedMessage(nonce, pin)))
        val challenge = DaemonFrame.parse(text("challenge"))
        assertEquals(DaemonFrame.Challenge(Direct.PROTOCOL, nonce), challenge)
        val welcome = DaemonFrame.parse(text("welcome")) as DaemonFrame.Welcome
        assertEquals("9bda95bda1ef8f1b61f6d47223f4a119", welcome.device)
        assertEquals("Ada's MacBook Pro", welcome.host.name)
        val hello = fixture.getValue("hello").jsonObject
        val key = hello.getValue("publicKey").jsonPrimitive.content.fromBase64Url()!!
        val signature = hello.getValue("signature").jsonPrimitive.content.fromBase64Url()!!
        assertTrue(verify(key, signature, Direct.signedMessage(nonce, pin)), "Rust's signature verifies with Java's crypto")
        assertFalse(verify(key, signature, Direct.signedMessage(pin, nonce)))
    }

    @Test
    fun aPairingLinkCarriesTheAddressPinCodeAndHost() {
        val link = PairingLink.parse(" ${fixture.getValue("link").jsonPrimitive.content}\n")
        assertEquals(RiverPilotAddress.Pinned("wss://ada-mac.tail1234.ts.net:8722/client", bytes("pin")), link.address)
        assertEquals(fixture.getValue("code").jsonPrimitive.content, link.code)
        assertEquals("7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f", link.host)
        assertEquals("Ada's MacBook Pro", link.name)
        assertFalse(link.toString().contains(link.code), "a logged link leaves the code out")
    }

    @Test
    fun aMalformedPairingLinkIsRefused() {
        val pin = ByteArray(32) { 1 }.base64Url()
        val code = ByteArray(32) { 2 }.base64Url()
        val url = "wss%3A%2F%2F192.168.1.20%3A8722%2Fclient"

        fun problem(text: String) = runCatching { PairingLink.parse(text) }.exceptionOrNull()?.message
        assertNull(problem("river-pilot://pair?v=1&url=$url&pin=$pin&code=$code&host=h&name=n"))
        assertTrue(problem("https://example.com/?v=1")!!.contains("isn’t a River Pilot pairing link"))
        assertEquals("This pairing link is version 3; update the River Pilot app.", problem("river-pilot://pair?v=3&url=$url"))
        assertEquals("The link has no node. Make a new code in River Pilot’s Settings → Phones.", problem("river-pilot://pair?v=2&url=$url&pin=$pin&code=$code&host=h"))
        assertTrue(problem("river-pilot://pair?v=1&url=ws%3A%2F%2Fh%3A1%2Fclient&pin=$pin&code=$code&host=h")!!.contains("not a wss://"))
        assertTrue(problem("river-pilot://pair?v=1&url=$url&pin=AAAA&code=$code&host=h")!!.contains("pin"))
        assertTrue(problem("river-pilot://pair?v=1&url=$url&pin=$pin&code=bad!&host=h")!!.contains("code is malformed"))
        assertTrue(problem("river-pilot://pair?v=1&url=$url&pin=$pin&code=$code")!!.contains("no host"))
        for (malformed in listOf("river-pilot://pair?v=1&url=%", "river-pilot://pair?v=1&url=%zz&pin=$pin", "river-pilot://pair?v=1&name=%E2%8")) {
            val thrown = runCatching { PairingLink.parse(malformed) }.exceptionOrNull()
            assertTrue(thrown is PairingLinkProblem, "$malformed: $thrown")
            assertTrue(thrown.message!!.contains("malformed"))
            assertFalse(thrown.message!!.contains("%"), "the problem does not repeat the link")
        }
    }

    @Test
    fun theHandshakeSignsTheChallengeAndThePinAndPairsWithTheCode() =
        runTest {
            val socket = DaemonSocket(listOf(text("challenge"), text("welcome")))
            val key = SoftwareDeviceKey()
            val welcome = DirectHandshake.run(socket, key, bytes("pin"), PairingClaim("the-code", "Pixel"))
            assertEquals("9bda95bda1ef8f1b61f6d47223f4a119", welcome.device)
            val hello = RiverPilotJson.parseToJsonElement(socket.sent.single()).jsonObject
            assertEquals("hello", hello.getValue("type").jsonPrimitive.content)
            assertEquals(65, key.publicKey.size)
            assertEquals(key.publicKey.base64Url(), hello.getValue("publicKey").jsonPrimitive.content)
            val pairing = hello.getValue("pairing").jsonObject
            assertEquals("the-code", pairing.getValue("code").jsonPrimitive.content)
            assertEquals("android", pairing.getValue("platform").jsonPrimitive.content)
            val signature = hello.getValue("signature").jsonPrimitive.content.fromBase64Url()!!
            assertTrue(verify(key.publicKey, signature, Direct.signedMessage(bytes("nonce"), bytes("pin"))))
            assertFalse(PairingClaim("the-code", "x").toString().contains("the-code"))
        }

    @Test
    fun aRefusalSaysWhyAndWhetherRetryingHelps() =
        runTest {
            for ((code, stops) in listOf(4001 to true, 4002 to false, 4003 to false, 4004 to true)) {
                val socket = DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(code, "Said by River Pilot"))
                val refusal =
                    assertFailsWith<DirectRefusal> { DirectHandshake.run(socket, SoftwareDeviceKey(), bytes("pin"), null) }
                assertEquals(code, refusal.code)
                assertEquals("Said by River Pilot", refusal.message)
                assertEquals(stops, refusal.stopsRetrying)
                assertTrue(DirectRefusal(code, "").message!!.isNotEmpty())
            }
        }

    @Test
    fun aChallengeOfAnotherProtocolIsNotAnswered() =
        runTest {
            val socket = DaemonSocket(listOf("""{"type":"challenge","protocol":2,"nonce":"${ByteArray(32).base64Url()}"}"""))
            assertFailsWith<DirectRefusal> { DirectHandshake.run(socket, SoftwareDeviceKey(), ByteArray(32), null) }
            assertTrue(socket.sent.isEmpty(), "no hello for a protocol this app does not speak")
        }

    @Test
    fun theOpenerOpensTheRequestAndClosesARefusedSocket() =
        runTest {
            val requests = ArrayList<RelayRequest>()
            val good = DaemonSocket(listOf(text("challenge"), text("welcome")))
            val welcomes = ArrayList<DaemonFrame.Welcome>()
            DirectOpener(
                { requests.add(it); good },
                SoftwareDeviceKey(),
                bytes("pin"),
                welcomed = { welcomes.add(it) },
            ).open(request)
            assertEquals(listOf(request), requests)
            assertEquals(listOf("9bda95bda1ef8f1b61f6d47223f4a119"), welcomes.map { it.device })

            val bad = DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, ""))
            val refused = ArrayList<DirectRefusal>()
            assertFailsWith<DirectRefusal> {
                DirectOpener({ bad }, SoftwareDeviceKey(), bytes("pin"), refused = { refused.add(it) }).open(request)
            }
            assertTrue(bad.closed)
            assertEquals(listOf(Direct.CLOSE_NOT_PAIRED), refused.map { it.code })
        }

    @Test
    fun anAdmittedSocketSealsWithoutDiscardingWhatItReceived() =
        runTest {
            // Replacing a connection seals it so its reader drains what it accepted. The wrapper
            // round an admitted socket must pass that on, not dispose of the socket at once.
            val good = DaemonSocket(listOf(text("challenge"), text("welcome")))
            val admitted = DirectOpener({ good }, SoftwareDeviceKey(), bytes("pin")).open(request)
            good.deliver("accepted")
            admitted.seal()
            assertTrue(good.sealed)
            assertFalse(good.closed)
            assertEquals("accepted", admitted.receive())
            assertFailsWith<IOException> { admitted.receive() }
            admitted.close()
            assertTrue(good.closed)
        }

    private fun link(code: String = ByteArray(32) { 0x5C }.base64Url()) =
        PairingLink(
            url = "wss://ada-mac.tail1234.ts.net:8722/client",
            pin = bytes("pin"),
            code = code,
            host = "h1",
            name = "Ada's Mac",
        )

    @Test
    fun aLinkPairsOnceItsRiverPilotWelcomesThePhoneAndTheCodeIsSentOnce() =
        runTest {
            val sockets = ArrayDeque(listOf(DaemonSocket(listOf(text("challenge"), text("welcome"))), DaemonSocket(listOf(text("challenge"), text("welcome")))))
            val opened = ArrayList<DaemonSocket>()
            val pins = ArrayList<ByteArray>()
            val events = ArrayList<DirectLink.Event>()
            val key = SoftwareDeviceKey()
            val link =
                DirectLink(null, { key }, { pin ->
                    pins.add(pin)
                    WebSocketOpener { req ->
                        assertEquals("wss://ada-mac.tail1234.ts.net:8722/client", req.url)
                        sockets.removeFirst().also(opened::add)
                    }
                }, { events.add(it) })
            assertFailsWith<DirectRefusal> { link.open(request) }.also { assertEquals(Direct.CLOSE_NOT_PAIRED, it.code) }

            link.pair(link(), "Pixel")
            assertTrue(link.pairing)
            link.open(request.copy(url = "wss://river-pilot.invalid/client"))
            val paired = (events.single() as DirectLink.Event.Paired).pairing
            assertEquals("9bda95bda1ef8f1b61f6d47223f4a119", paired.device)
            assertEquals("Ada's MacBook Pro", paired.hostName)
            assertTrue(pins.all { it.contentEquals(bytes("pin")) }, "only the pinned key is trusted")
            assertFalse(link.pairing)
            assertNotNull(RiverPilotJson.parseToJsonElement(opened[0].sent.single()).jsonObject["pairing"])

            link.open(request)
            assertNull(RiverPilotJson.parseToJsonElement(opened[1].sent.single()).jsonObject["pairing"], "the code is spent")
            assertEquals(paired, DirectPairing.from(paired.json))
        }

    /** A link whose sockets are `sockets`, in order, and the events it emits. */
    private fun scripted(vararg sockets: DaemonSocket): Triple<DirectLink, ArrayDeque<DaemonSocket>, ArrayList<DirectLink.Event>> {
        val left = ArrayDeque(sockets.toList())
        val events = ArrayList<DirectLink.Event>()
        val link = DirectLink(null, { SoftwareDeviceKey() }, { WebSocketOpener { left.removeFirst() } }, { events.add(it) })
        return Triple(link, left, events)
    }

    private fun DaemonSocket.helloCode(): String? =
        RiverPilotJson.parseToJsonElement(sent.single()).jsonObject["pairing"]?.jsonObject?.get("code")?.jsonPrimitive?.content

    @Test
    fun aCodeSpentByAnAttemptWhoseWelcomeWasLostPairsByTheKeyAlone() =
        runTest {
            // The first attempt's hello pairs the phone, but its welcome never
            // arrives; the code is spent when the next attempt sends it again.
            val lost = DaemonSocket(listOf(text("challenge")), IOException("connection reset"))
            val spent = DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_CODE_REFUSED, "This code was already used."))
            val byKey = DaemonSocket(listOf(text("challenge"), text("welcome")))
            val (link, _, events) = scripted(lost, spent, byKey)
            val code = ByteArray(32) { 0x5C }.base64Url()
            link.pair(link(code), "Pixel")
            assertFailsWith<IOException> { link.open(request) }
            assertTrue(link.pairing, "still pairing")
            link.open(request)
            val paired = (events.single() as DirectLink.Event.Paired).pairing
            assertEquals("9bda95bda1ef8f1b61f6d47223f4a119", paired.device)
            assertFalse(link.pairing)
            assertEquals(code, lost.helloCode())
            assertEquals(code, spent.helloCode())
            assertNull(byKey.helloCode(), "the key alone, once the code was refused")
        }

    @Test
    fun aCodeRefusedOnTheFirstAttemptIsARefusalNeverARetryByTheKey() =
        runTest {
            // A River Pilot that would admit this phone's key.
            val (link, left, events) =
                scripted(
                    DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_CODE_REFUSED, "This code expired.")),
                    DaemonSocket(listOf(text("challenge"), text("welcome"))),
                )
            link.pair(link(), "Pixel")
            assertEquals(Direct.CLOSE_CODE_REFUSED, assertFailsWith<DirectRefusal> { link.open(request) }.code)
            assertEquals(DirectLink.Event.PairingFailed("This code expired.", restored = false), events.single())
            assertEquals(1, left.size, "no other socket was opened")
        }

    @Test
    fun aCodeRefusedAfterALostAttemptOfAPhoneTheRiverPilotDoesNotKnowIsTheCodesRefusal() =
        runTest {
            val (link, left, events) =
                scripted(
                    DaemonSocket(listOf(text("challenge")), IOException("connection reset")),
                    DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_CODE_REFUSED, "This code was already used.")),
                    DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Not paired.")),
                )
            link.pair(link(), "Pixel")
            assertFailsWith<IOException> { link.open(request) }
            assertEquals(Direct.CLOSE_CODE_REFUSED, assertFailsWith<DirectRefusal> { link.open(request) }.code)
            assertEquals(DirectLink.Event.PairingFailed("This code was already used.", restored = false), events.single())
            assertTrue(left.isEmpty())
            assertFalse(link.pairing)
        }

    @Test
    fun aRefusedCodeGoesBackToTheRiverPilotPairedBefore() =
        runTest {
            val saved = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            val urls = ArrayList<String>()
            val sockets =
                ArrayDeque(
                    listOf(
                        DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_CODE_REFUSED, "This code expired.")),
                        DaemonSocket(listOf(text("challenge"), welcome(saved))),
                    ),
                )
            val events = ArrayList<DirectLink.Event>()
            val link =
                DirectLink(saved, { SoftwareDeviceKey() }, { WebSocketOpener { req -> urls.add(req.url); sockets.removeFirst() } }, { events.add(it) })
            link.pair(link(), "Pixel")
            val refused = assertFailsWith<PairingRefused> { link.open(request) }
            assertEquals(Direct.CLOSE_CODE_REFUSED, refused.refusal.code, "not final: the next connect goes to the River Pilot from before")
            assertEquals(DirectLink.Event.PairingFailed("This code expired.", restored = true), events.single())
            assertFalse(link.pairing)
            link.open(request)
            assertEquals(listOf("wss://ada-mac.tail1234.ts.net:8722/client", "wss://old.example:8722/client"), urls)
        }

    @Test
    fun aPhoneRemovedOnTheDesktopIsToldAndForgetsThePairing() =
        runTest {
            val saved = DirectPairing("wss://ada-mac.tail1234.ts.net:8722/client", bytes("pin"), "h1", "Ada's Mac", "d1")
            val events = ArrayList<DirectLink.Event>()
            val link =
                DirectLink(
                    saved,
                    { SoftwareDeviceKey() },
                    { WebSocketOpener { DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Removed.")) } },
                    { events.add(it) },
                )
            assertFailsWith<DirectRefusal> { link.open(request) }
            assertEquals(DirectLink.Event.Removed(saved), events.single())
            assertEquals(Direct.CLOSE_NOT_PAIRED, assertFailsWith<DirectRefusal> { link.open(request) }.code)
            assertEquals(1, events.size, "a second refusal is not a second removal")
        }

    @Test
    fun aRemovedPhoneStopsRetryingUntilAskedAgain() =
        runTest {
            var attempts = 0
            val client =
                RelayClient(
                    "wss://ada-mac.tail1234.ts.net:8722/client",
                    DirectOpener(
                        {
                            attempts += 1
                            DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Removed"))
                        },
                        SoftwareDeviceKey(),
                        bytes("pin"),
                    ),
                    StandardTestDispatcher(testScheduler),
                    RelayTiming(firstBackoff = 1, maxBackoff = 1),
                    now = { testScheduler.currentTime },
                    jitter = { 1.0 },
                )
            client.start()
            runCurrent()
            advanceTimeBy(10_000)
            runCurrent()
            assertEquals(1, attempts, "a removed phone does not knock again by itself")
            assertEquals(listOf<ConnectionState>(ConnectionState.Offline("Removed")), client.states())
            client.reconnectNow()
            runCurrent()
            assertEquals(2, attempts, "the user asking connects again")
            client.close()
        }

    @Test
    fun aPairingCancelledDuringItsHandshakeNeitherPairsNorReplacesTheRiverPilotPairedBefore() =
        runTest {
            val saved = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            val pairingSocket = DaemonSocket(listOf(text("challenge")))
            val urls = ArrayList<String>()
            val events = ArrayList<DirectLink.Event>()
            val link =
                DirectLink(saved, { SoftwareDeviceKey() }, { WebSocketOpener { req -> urls.add(req.url); pairingSocket } }, { events.add(it) })
            link.pair(link(), "Pixel")
            val before = link.epoch
            val opening = async { runCatching { link.open(request) } }
            runCurrent()
            assertEquals(1, pairingSocket.sent.size, "the hello went out; the welcome is still on its way")
            link.cancelPairing()
            assertTrue(link.epoch > before)
            pairingSocket.deliver(text("welcome"))
            assertTrue(opening.await().isFailure, "a cancelled pairing's socket is not handed on")
            assertTrue(pairingSocket.closed)
            assertTrue(events.isEmpty(), "no Paired for a pairing the user cancelled")
            assertFalse(link.pairing)
        }

    @Test
    fun aLateRemovalFromTheRiverPilotPairedBeforeLeavesTheNewPairingAlone() =
        runTest {
            val saved = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            // The old River Pilot admits the phone, then removes it once the new one has paired.
            val old = DaemonSocket(listOf(text("challenge"), welcome(saved)), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Removed."))
            val new = DaemonSocket(listOf(text("challenge"), text("welcome")))
            val events = ArrayList<DirectLink.Event>()
            val link =
                DirectLink(
                    saved,
                    { SoftwareDeviceKey() },
                    { WebSocketOpener { req -> if (req.url.contains("old.example")) old else new } },
                    { events.add(it) },
                )
            val oldConnection = link.open(request)
            link.pair(link(), "Pixel")
            link.open(request)
            val paired = (events.single() as DirectLink.Event.Paired).pairing
            val epoch = link.epoch
            assertEquals(Direct.CLOSE_NOT_PAIRED, assertFailsWith<DirectRefusal> { oldConnection.receive() }.code)
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Paired(paired)), events, "the old River Pilot's removal is not the new one's")
            assertEquals(epoch, link.epoch)
            assertFalse(link.pairing)
        }

    @Test
    fun aRemovalThePingSeesFirstIsStillARemovalAndStopsRetrying() =
        runTest {
            val saved = DirectPairing("wss://ada-mac.tail1234.ts.net:8722/client", bytes("pin"), "h1", "Ada's Mac", "d1")
            var attempts = 0
            val events = ArrayList<DirectLink.Event>()
            val socket = DaemonSocket(listOf(text("challenge"), welcome(saved)))
            socket.pingFailure = RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Removed.")
            val link =
                DirectLink(
                    saved,
                    { SoftwareDeviceKey() },
                    { WebSocketOpener { attempts += 1; socket } },
                    { events.add(it) },
                )
            val client =
                RelayClient(
                    "wss://ada-mac.tail1234.ts.net:8722/client",
                    link,
                    StandardTestDispatcher(testScheduler),
                    RelayTiming(firstBackoff = 1, maxBackoff = 1, pingEvery = 1_000),
                    now = { testScheduler.currentTime },
                    jitter = { 1.0 },
                )
            try {
                client.start()
                runCurrent()
                advanceTimeBy(1_500)
                runCurrent()
                assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Removed(saved)), events, "reported once, from the ping")
                advanceTimeBy(10_000)
                runCurrent()
                assertEquals(1, attempts, "a removal the ping saw does not knock again")
                assertTrue(client.states().last() is ConnectionState.Offline)
            } finally {
                client.close()
            }
        }

    /** The app's side, applying link events later as its main thread would. */
    private class App(
        var pairing: DirectPairing?,
    ) {
        val queued = ArrayList<Pair<DirectLink.Event, Long>>()
        var notice: String? = null
        var failure: String? = null
        lateinit var link: DirectLink

        fun deliver() {
            val batch = queued.toList()
            queued.clear()
            for ((event, at) in batch) {
                val outcome = PairingProjection.apply(event, at, link.snapshot())
                pairing = outcome.pairing
                if (outcome.clearsNotice) notice = null
                outcome.notice?.let { notice = it }
                outcome.failure?.let { failure = it }
            }
        }
    }

    private fun app(
        saved: DirectPairing?,
        sockets: (RelayRequest) -> WebSocketConnection,
    ): App {
        val app = App(saved)
        app.link = DirectLink(saved, { SoftwareDeviceKey() }, { WebSocketOpener { req -> sockets(req) } }, { app.queued.add(it to app.link.epoch) })
        return app
    }

    @Test
    fun aRemovalAppliedAfterAnotherPairingStartedStillForgetsTheOldRiverPilot() =
        runTest {
            val old = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            val app =
                app(old) { req ->
                    if (req.url.contains("old.example")) {
                        DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_NOT_PAIRED, "Removed."))
                    } else {
                        DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_CODE_REFUSED, "This code expired."))
                    }
                }
            assertFailsWith<DirectRefusal> { app.link.open(request) }
            // The user starts pairing another River Pilot before the removal reaches the main thread.
            app.link.pair(link(), "Pixel")
            app.deliver()
            assertNull(app.pairing, "the removal still forgets the old River Pilot")
            assertTrue(app.notice!!.contains("Old Mac removed this phone"))
            assertFailsWith<DirectRefusal> { app.link.open(request) }
            app.deliver()
            assertEquals("This code expired.", app.failure)
            assertNull(app.pairing)
            assertNull(app.link.snapshot().settled, "the app and the link agree")
        }

    @Test
    fun aPairingAppliedAfterAnotherAttemptStartedIsWhatThatAttemptGoesBackTo() =
        runTest {
            val old = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            val app = app(old) { DaemonSocket(listOf(text("challenge"), text("welcome"))) }
            app.link.pair(link(), "Pixel")
            app.link.open(request)
            val paired = (app.queued.single().first as DirectLink.Event.Paired).pairing
            // A third link is confirmed before the pairing reaches the main thread, then cancelled.
            app.link.pair(link(ByteArray(32) { 0x33 }.base64Url()), "Pixel")
            app.deliver()
            assertEquals(paired, app.pairing, "not the River Pilot from before")
            app.link.cancelPairing()
            assertEquals(paired, app.link.snapshot().settled)
            assertEquals(app.link.snapshot().settled, app.pairing)
        }

    @Test
    fun aSuspensionAppliedAfterAnotherPairingStartedDoesNotSuspendIt() =
        runTest {
            val saved = DirectPairing("wss://ada-mac.tail1234.ts.net:8722/client", bytes("pin"), "h1", "Ada's Mac", "d1")
            val app = app(saved) { DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_OFF, "Off.")) }
            assertFailsWith<DirectRefusal> { app.link.open(request) }
            val (event, at) = app.queued.single()
            assertTrue(PairingProjection.apply(event, at, app.link.snapshot()).suspend, "still current: suspends")
            app.link.pair(link(), "Pixel")
            assertFalse(PairingProjection.apply(event, at, app.link.snapshot()).suspend, "the new attempt is not suspended")
        }

    @Test
    fun aNewPairingKeepsOnlyARouteIntoItsOwnRiverPilot() {
        val b = DirectPairing("wss://b.example:8722/client", ByteArray(32) { 2 }, "b", "B", "d2")
        assertNull(PairingProjection.route(ThreadKey("a", "t1"), b), "a thread of the River Pilot before closes")
        assertEquals(ThreadKey("b", "t2"), PairingProjection.route(ThreadKey("b", "t2"), b))
        assertNull(PairingProjection.route(ThreadKey("b", "t2"), null))
    }

    @Test
    fun aRefusedCodeReconnectsToTheRiverPilotBeforeByItselfAndItsPhonesOffStaysFinal() =
        runTest {
            val old = DirectPairing("wss://old.example:8722/client", ByteArray(32) { 9 }, "old", "Old Mac", "d0")
            val opened = ArrayList<String>()
            val events = ArrayList<DirectLink.Event>()
            val link =
                DirectLink(
                    old,
                    { SoftwareDeviceKey() },
                    {
                        WebSocketOpener { req ->
                            opened.add(req.url)
                            if (req.url.contains("old.example")) {
                                // Admits the phone, then turns phones off.
                                DaemonSocket(listOf(text("challenge"), welcome(old)), RelayError.SocketClosed(Direct.CLOSE_OFF, "Phones are off."))
                            } else {
                                // Final for this River Pilot, but not for the one paired before.
                                DaemonSocket(listOf(text("challenge")), RelayError.SocketClosed(Direct.CLOSE_OFF, "Phones are off here."))
                            }
                        }
                    },
                    { events.add(it) },
                )
            link.pair(link(), "Pixel")
            val client =
                RelayClient(
                    "wss://ada-mac.tail1234.ts.net:8722/client",
                    link,
                    StandardTestDispatcher(testScheduler),
                    RelayTiming(firstBackoff = 1, maxBackoff = 1),
                    now = { testScheduler.currentTime },
                    jitter = { 1.0 },
                )
            try {
                client.start()
                runCurrent()
                advanceTimeBy(100)
                runCurrent()
                assertEquals(
                    listOf("wss://ada-mac.tail1234.ts.net:8722/client", "wss://old.example:8722/client"),
                    opened,
                    "the client went back to the River Pilot from before by itself",
                )
                assertEquals(DirectLink.Event.PairingFailed("Phones are off here.", restored = true), events[0])
                assertTrue(events[1] is DirectLink.Event.Suspended, "that River Pilot's phones-off is its own, and final")
                advanceTimeBy(10_000)
                runCurrent()
                assertEquals(2, opened.size, "nothing reconnects after it")
            } finally {
                client.close()
            }
        }

    @Test
    fun aCertificatePinTrustsExactlyThatKeyOverRealTls() {
        val held = HeldCertificate.Builder().ecdsa256().addSubjectAlternativeName("river-pilot.local").build()
        val other = HeldCertificate.Builder().ecdsa256().build()
        val server = MockWebServer()
        server.useHttps(HandshakeCertificates.Builder().heldCertificate(held).build().sslSocketFactory(), false)
        val upgraded = Channel<WebSocket>(Channel.UNLIMITED)
        repeat(2) {
            server.enqueue(
                MockResponse().withWebSocketUpgrade(
                    object : WebSocketListener() {
                        override fun onOpen(
                            webSocket: WebSocket,
                            response: Response,
                        ) {
                            upgraded.trySend(webSocket)
                        }
                    },
                ),
            )
        }
        server.start()
        try {
            val url = "wss://127.0.0.1:${server.port}/client"
            runBlocking {
                withTimeout(10_000) {
                    val good = OkHttpWebSocketOpener(certificatePin = Direct.pin(held.certificate)).open(RelayRequest(url, 5_000))
                    val accepted = server.takeRequest()
                    assertNull(accepted.getHeader("Origin"), "no Origin goes to a daemon")
                    good.close()
                    val error =
                        assertFailsWith<RelayError.CertificateRejected> {
                            OkHttpWebSocketOpener(certificatePin = Direct.pin(other.certificate)).open(RelayRequest(url, 5_000))
                        }
                    assertTrue(error.message!!.contains("certificate"), error.message)
                }
            }
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun base64UrlRoundTripsWithoutPadding() {
        for (count in 0 until 40) {
            val data = ByteArray(count) { (it * 37 + 250).toByte() }
            val text = data.base64Url()
            assertFalse(text.contains('=') || text.contains('+') || text.contains('/'))
            assertTrue(text.fromBase64Url()!!.contentEquals(data))
        }
        assertNull("a+b/".fromBase64Url())
    }

    @Test
    fun x963IsAlways65Bytes() {
        repeat(20) { assertEquals(65, SoftwareDeviceKey().publicKey.size) }
        assertEquals(4, SoftwareDeviceKey().publicKey[0].toInt())
    }
}
