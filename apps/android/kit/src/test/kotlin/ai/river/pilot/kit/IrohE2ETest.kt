package ai.river.pilot.kit

import java.io.File
import java.net.ServerSocket
import java.nio.file.Files
import java.nio.file.Path
import java.util.Collections
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.test.fail
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assume.assumeTrue
import uniffi.river_pilot_mobile_ffi.DeviceInfo
import uniffi.river_pilot_mobile_ffi.EndpointConfig
import uniffi.river_pilot_mobile_ffi.PairingClaim as CoreClaim
import uniffi.river_pilot_mobile_ffi.PairingLink as CoreLink
import uniffi.river_pilot_mobile_ffi.PhoneClient
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.Platform
import uniffi.river_pilot_mobile_ffi.newTransportSecret
import uniffi.river_pilot_mobile_ffi.parsePairingLink

/**
 * The phone against real river-pilot-daemons. `scripts/android-test.sh direct` builds this checkout's
 * daemon and one from the latest release before Iroh, and passes their paths in `riverPilot.e2e.daemon`
 * and `riverPilot.e2e.olderDaemon`; without them the tests are skipped.
 *
 * Each test runs its computer in a home of its own under /tmp, phones on loopback only, with no
 * relay and no lookup, and stops only the daemons it started. The phone is the kit as the app wires
 * it: `DirectLink` over the Iroh route (river-pilot-mobile-ffi, built for this computer) and the pinned
 * `wss://` route (OkHttp), under a `RelayClient`; its keys are software keys.
 */
class IrohE2ETest {
    private val daemon = System.getProperty("riverPilot.e2e.daemon").orEmpty()
    private val olderDaemon = System.getProperty("riverPilot.e2e.olderDaemon").orEmpty()
    private val closing = mutableListOf<AutoCloseable>()

    private fun <T : AutoCloseable> T.closedAfter(): T = also { closing.add(0, it) }

    @AfterTest
    fun close() {
        for (each in closing) runCatching { each.close() }
    }

    private fun skipUnlessRun() =
        assumeTrue(
            "run through scripts/android-test.sh direct",
            daemon.isNotEmpty() && olderDaemon.isNotEmpty(),
        )

    /** This checkout's daemon, with phones on over Iroh: loopback only, no relay, no lookup. */
    private fun updatedComputer(): Computer =
        Computer().closedAfter().also {
            it.start(daemon)
            it.cli(
                "phones",
                "enable",
                "--relays",
                "none",
                "--lookup",
                "none",
                "--listen",
                "127.0.0.1",
            )
        }

    @Test
    fun aPhonePairsOverIrohOnceAllowedShowingTheComputersDigitsAndARevokeEndsIt() {
        skipUnlessRun()
        val computer = updatedComputer()
        val pairing = computer.pairing().closedAfter()
        val linkText = pairing.offer.getValue("link").jsonPrimitive.content
        val link = PairingLink.parse(linkText)
        val iroh = assertNotNull(link.address as? RiverPilotAddress.Iroh, linkText)
        val phone = Phone().closedAfter()
        phone.direct.pair(link, "Android e2e")
        phone.start()

        // Both show the same six digits, computed on each side from this connection.
        val digits = phone.waitFor("the phone shows digits") { phone.digits }
        val asked = pairing.until("awaitingApproval")
        assertEquals(digits, asked.string("digits"), "the phone shows the computer's digits")
        assertEquals("Android e2e", asked.string("name"))
        assertEquals(Phone.MODEL, asked.string("model"))
        assertTrue(
            phone.events.none { it is DirectLink.Event.Paired },
            "nothing is paired before Allow",
        )
        pairing.answer("allow")
        pairing.until("paired")

        val paired =
            phone.waitFor("paired") {
                phone.events.filterIsInstance<DirectLink.Event.Paired>().singleOrNull()?.pairing
            }
        assertEquals(iroh.endpointId, paired.iroh?.endpointId)
        assertNull(paired.pinned, "this computer serves no wss://")
        assertEquals(link.host, paired.hostId)
        phone.eventually("open") { phone.open }
        assertNotNull(phone.snapshot(link.host)["threads"])

        val listed = computer.phones().single()
        assertEquals(paired.device, listed.string("id"))
        assertEquals("android", listed.string("platform"))
        assertEquals(Phone.MODEL, listed.string("model"))
        assertEquals(Phone.OS, listed.string("os"))
        assertEquals(Phone.APP_VERSION, listed.string("appVersion"))
        assertEquals("direct", listed.string("path"))
        assertEquals(true, listed["connected"]?.jsonPrimitive?.content?.toBoolean())

        // Revoked while connected: the phone hears it at once, forgets the pairing, and stops.
        computer.cli("phones", "revoke", paired.device)
        val removed =
            phone.waitFor("removed") {
                phone.events.filterIsInstance<DirectLink.Event.Removed>().singleOrNull()
            }
        assertEquals(paired.device, removed.pairing.device)
        phone.eventually("offline") { phone.state is ConnectionState.Offline }
        assertEquals(emptyList(), computer.phones())

        // The computer keeps no record of a revoked phone: its later dials are refused as not
        // paired, which the kit takes as removal too.
        val later =
            assertFailsWith<PhoneException.Closed> {
                runBlocking {
                    withTimeout(WAIT) { phone.client.connect(iroh.daemon(), null).next() }
                }
            }
        assertEquals(Direct.CLOSE_NOT_PAIRED.toUShort(), later.code)
        assertEquals("not paired", later.reason)
        assertTrue((later.meaning() as DirectRefusal).stopsRetrying)
    }

    @Test
    fun aDeniedPhoneIsRefusedAndACancelledOneEndsItsCode() {
        skipUnlessRun()
        val computer = updatedComputer()

        // Deny: refused with 4005; nothing is paired.
        val denying = computer.pairing().closedAfter()
        val denyLink = PairingLink.parse(denying.offer.getValue("link").jsonPrimitive.content)
        val denied = Phone().closedAfter()
        denied.direct.pair(denyLink, "Denied phone")
        denied.start()
        val shown = denied.waitFor("the phone shows digits") { denied.digits }
        assertEquals(shown, denying.until("awaitingApproval").string("digits"))
        denying.answer("deny")
        denying.until("denied")
        val failed =
            denied.waitFor("refused") {
                denied.events.filterIsInstance<DirectLink.Event.PairingFailed>().singleOrNull()
            }
        assertEquals("Refused on ${denyLink.name}.", failed.reason)
        assertTrue(denied.events.none { it is DirectLink.Event.Paired })

        // The user's Cancel while waiting for Allow: the phone closes with 4007 and the computer
        // ends the attempt and closes the code.
        val cancelling = computer.pairing().closedAfter()
        val cancelText = cancelling.offer.getValue("link").jsonPrimitive.content
        val cancelled = Phone().closedAfter()
        cancelled.direct.pair(PairingLink.parse(cancelText), "Cancelled phone")
        cancelled.start()
        cancelled.waitFor("the phone shows digits") { cancelled.digits }
        cancelling.until("awaitingApproval")
        cancelled.cancelPairing()
        cancelling.until("cancelled")

        // The code is spent: presented again, it is refused as expired (4002).
        val claim = assertNotNull(parsePairingLink(cancelText) as? CoreLink.V2)
        val again = Phone().closedAfter()
        val refusal =
            assertFailsWith<PhoneException.Closed> {
                runBlocking {
                    withTimeout(WAIT) {
                        again.client
                            .connect(claim.daemon, CoreClaim(claim.code, "Cancelled phone"))
                            .next()
                    }
                }
            }
        assertEquals(Direct.CLOSE_CODE_REFUSED.toUShort(), refusal.code)
        assertEquals(Direct.REASON_EXPIRED, refusal.reason)
        assertEquals(emptyList(), computer.phones())
    }

    @Test
    fun aPhonePairedBeforeIrohMovesByItselfGoesBackOnARollbackAndMovesAgain() {
        skipUnlessRun()
        // A computer from before Iroh pairs the phone over its pinned wss://.
        val computer = Computer().closedAfter()
        computer.start(olderDaemon)
        val port = ServerSocket(0).use { it.localPort }
        computer.cli("phones", "enable", "--address", "127.0.0.1", "--port", "$port")
        val linkText =
            RiverPilotJson.parseToJsonElement(computer.cli("pair", "--json")).jsonObject.string("link")
        val link = PairingLink.parse(linkText)
        val pinned = assertNotNull(link.address as? RiverPilotAddress.Pinned, linkText)
        val phone = Phone().closedAfter()
        phone.direct.pair(link, "Android e2e")
        phone.start()
        val v1 =
            phone.waitFor("paired") {
                phone.events.filterIsInstance<DirectLink.Event.Paired>().singleOrNull()?.pairing
            }
        assertEquals(pinned, v1.pinned)
        assertNull(v1.iroh)
        phone.eventually("open") { phone.open }
        assertNotNull(phone.snapshot(link.host)["threads"])
        val before = computer.olderPhones().single()
        assertEquals(v1.device, before.string("id"))
        assertEquals("android", before.string("platform"))
        pinnedPathRefusesOthers(pinned)

        // Updated: its wss:// welcome offers Iroh. The phone dials Iroh beside wss://, swaps once
        // no call is in flight, and keeps its row; nobody pairs again. Calls go on throughout,
        // one after another, and none fails.
        computer.stop()
        phone.eventually("the phone sees it stop") { !phone.open }
        computer.connections()
        computer.start(daemon)
        phone.eventually("open on wss://") { phone.open }
        phone.callsThrough(link.host) {
            phone.waitFor("moved", MOVE) {
                phone.saved?.takeIf {
                    it.irohFirst &&
                        phone.iroh.path.value != null &&
                        computer.phones().singleOrNull()?.string("path") == "direct"
                }
            }
        }
        println(
            "E2E move: turned away at ${phone.turnedAway.toList()}; states ${phone.timeline.toList()}"
        )
        val moved = assertNotNull(phone.saved)
        assertEquals(pinned, moved.pinned, "the v1 address and pin are kept for a rollback")
        assertEquals(computer.endpointId(), moved.iroh?.endpointId)
        assertTrue(moved.irohFirst)
        val after = computer.phones().single()
        assertEquals(before.string("id"), after.string("id"), "the same row")
        assertEquals(before.string("pairedAt"), after.string("pairedAt"), "the pairing from before")
        assertEquals(Phone.MODEL, after.string("model"), "the Iroh hello describes the phone")
        assertEquals(
            1,
            phone.events.filterIsInstance<DirectLink.Event.Paired>().size,
            "no pairing again",
        )

        // Rolled back: Iroh reaches nothing, the phone goes back to wss://, and the computer's
        // welcome, with no `iroh`, makes the pairing wss://-first again.
        computer.stop()
        phone.eventually("the phone sees it stop") { !phone.open }
        computer.start(olderDaemon)
        phone.callsThrough(link.host) {
            phone.waitFor("back on wss://", MOVE) {
                phone.saved?.takeIf {
                    !it.irohFirst &&
                        phone.open &&
                        computer.olderPhones().singleOrNull()?.let {
                            it["connected"]?.jsonPrimitive?.content == "true"
                        } == true
                }
            }
        }
        println(
            "E2E rollback: turned away at ${phone.turnedAway.toList()}; states ${phone.timeline.toList()}"
        )
        assertEquals(pinned, phone.saved?.pinned)
        assertEquals(
            moved.iroh?.endpointId,
            phone.saved?.iroh?.endpointId,
            "the endpoint it moved to is kept",
        )
        assertEquals(before.string("id"), computer.olderPhones().single().string("id"))

        // Updated again: it moves again, with no network change since Iroh failed, to the same
        // endpoint.
        computer.stop()
        phone.eventually("the phone sees it stop") { !phone.open }
        computer.start(daemon)
        phone.callsThrough(link.host) {
            phone.waitFor("moved again", MOVE) {
                phone.saved?.takeIf {
                    it.irohFirst && computer.phones().singleOrNull()?.string("path") == "direct"
                }
            }
        }
        println(
            "E2E moved again: turned away at ${phone.turnedAway.toList()}; states ${phone.timeline.toList()}"
        )
        assertEquals(moved.iroh?.endpointId, phone.saved?.iroh?.endpointId)
        assertEquals(before.string("id"), computer.phones().single().string("id"))
    }

    @Test
    fun aPhonePairedOverIrohOnAChosenAddressUsesItsFallbackThroughARollbackAndIsBackOnIrohOnceUpdated() {
        skipUnlessRun()
        // A computer listening on an address the user chose pairs the phone over Iroh, and names in
        // its welcome the wss:// fallback a build of it from before Iroh would serve there.
        val computer = updatedComputer()
        val pairing = computer.pairing().closedAfter()
        val link = PairingLink.parse(pairing.offer.getValue("link").jsonPrimitive.content)
        val phone = Phone().closedAfter()
        phone.direct.pair(link, "Android e2e")
        phone.start()
        phone.waitFor("the phone shows digits") { phone.digits }
        pairing.until("awaitingApproval")
        pairing.answer("allow")
        pairing.until("paired")
        val paired =
            phone.waitFor("paired") {
                phone.events.filterIsInstance<DirectLink.Event.Paired>().singleOrNull()?.pairing
            }
        val fallback =
            assertNotNull(paired.fallback, "a computer on chosen addresses names a fallback")
        assertTrue(fallback.url.startsWith("wss://127.0.0.1:"), fallback.url)
        assertEquals(Direct.PIN_BYTES, fallback.pin.size)
        assertNull(paired.pinned, "this build serves no wss://: the fallback is not its path")
        assertTrue(paired.irohFirst)
        phone.eventually("open") { phone.open }
        val before = computer.phones().single()

        // Rolled back: the build from before Iroh serves wss:// on the fallback, with the phone's
        // row. Iroh reaches nothing, so the phone dials the fallback, and stays Iroh-first.
        computer.stop()
        phone.eventually("the phone sees it stop") { !phone.open }
        computer.start(olderDaemon)
        phone.callsThrough(link.host) {
            phone.eventually("on the fallback", MOVE) {
                phone.open &&
                    computer.olderPhones().singleOrNull()?.let {
                        it["connected"]?.jsonPrimitive?.content == "true"
                    } == true
            }
        }
        println(
            "E2E fallback: turned away at ${phone.turnedAway.toList()}; states ${phone.timeline.toList()}"
        )
        assertEquals(before.string("id"), computer.olderPhones().single().string("id"))
        val rolledBack = assertNotNull(phone.saved)
        assertTrue(rolledBack.irohFirst, "the fallback never comes first")
        assertNull(rolledBack.pinned, "nor becomes the pairing's path")
        assertEquals(fallback, rolledBack.fallback)

        // Updated again: that build serves no wss://, and the phone is back on Iroh with no user
        // action, in the row it paired in.
        computer.stop()
        phone.eventually("the phone sees it stop") { !phone.open }
        computer.start(daemon)
        phone.callsThrough(link.host) {
            phone.eventually("back on Iroh", MOVE) {
                computer.phones().singleOrNull()?.let {
                    it.string("path") == "direct" &&
                        it["connected"]?.jsonPrimitive?.content == "true"
                } == true
            }
        }
        println(
            "E2E back on Iroh: turned away at ${phone.turnedAway.toList()}; states ${phone.timeline.toList()}"
        )
        val after = computer.phones().single()
        assertEquals(before.string("id"), after.string("id"), "the same row")
        assertEquals(before.string("pairedAt"), after.string("pairedAt"), "the pairing from before")
        val back = assertNotNull(phone.saved)
        assertTrue(back.irohFirst)
        assertNull(back.pinned)
        assertEquals(
            1,
            phone.events.filterIsInstance<DirectLink.Event.Paired>().size,
            "no pairing again",
        )
    }

    /**
     * On the pinned path, another key is refused as not paired, and another certificate is never
     * trusted.
     */
    private fun pinnedPathRefusesOthers(pinned: RiverPilotAddress.Pinned) = runBlocking {
        withTimeout(WAIT) {
            val request = RelayRequest(pinned.url, 10_000)
            val stranger =
                DirectOpener(
                    OkHttpWebSocketOpener(certificatePin = pinned.pin),
                    SoftwareDeviceKey(),
                    pinned.pin,
                )
            val refusal = assertFailsWith<DirectRefusal> { stranger.open(request) }
            assertEquals(Direct.CLOSE_NOT_PAIRED, refusal.code)
            val otherPin = pinned.pin.copyOf().also { it[0] = (it[0].toInt() xor 1).toByte() }
            val impostor =
                assertFailsWith<DirectRefusal> {
                    DirectOpener(
                            OkHttpWebSocketOpener(certificatePin = otherPin),
                            SoftwareDeviceKey(),
                            otherPin,
                        )
                        .open(request)
                }
            assertEquals(Direct.CERTIFICATE_CHANGED, impostor.code)
        }
    }

    /** A computer: river-pilot-daemons run one at a time in one isolated home. */
    private class Computer : AutoCloseable {
        val home: File = Files.createTempDirectory(Path.of("/tmp"), "river-pilot-android-e2e.").toFile()
        private val config = File(home, "config")
        private var running: Process? = null
        private var binary: String? = null
        private var starts = 0

        init {
            for (folder in listOf("config", "run", "workspace")) File(home, folder).mkdirs()
            File(config, "config.toml")
                .writeText("keepAwake = false\ndefaultWorkspace = \"${File(home, "workspace")}\"\n")
        }

        /** Runs `binary` here, as nothing else: only this home's variables reach it. */
        private fun process(vararg command: String): ProcessBuilder =
            ProcessBuilder(*command).apply {
                val variables = environment()
                variables.keys.removeIf { it.startsWith("RIVER_PILOT_") || it.startsWith("XDG_") }
                variables["HOME"] = home.path
                variables["RIVER_PILOT_CONFIG_DIR"] = config.path
                variables["RIVER_PILOT_DATA_DIR"] = File(home, "data").path
                variables["XDG_STATE_HOME"] = File(home, "state").path
                variables["XDG_RUNTIME_DIR"] = File(home, "run").path
            }

        fun start(binary: String) {
            check(running == null) { "a daemon runs here already" }
            val log = File(home, "daemon-${++starts}.log")
            val process =
                process(binary, "run").redirectErrorStream(true).redirectOutput(log).start()
            running = process
            this.binary = binary
            val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(WAIT)
            // The CLI's own behaviour: `status` exits 0 whether or not the daemon runs, and says
            // which in `running`.
            while (!answers()) {
                if (!process.isAlive) fail("river-pilot-daemon exited:\n${log.readText()}")
                if (System.nanoTime() > deadline)
                    fail("river-pilot-daemon did not start:\n${log.readText()}")
                Thread.sleep(100)
            }
        }

        /**
         * Stops the daemon this computer started, and nothing else: SIGTERM to that process, as a
         * service manager stops it. The CLI's own behaviour: `river-pilot-daemon stop` stops only a
         * daemon `river-pilot-daemon start` runs, through its pidfile, and this one runs `run`.
         */
        fun stop() {
            val process = running ?: return
            process.destroy()
            if (!process.waitFor(WAIT, TimeUnit.MILLISECONDS)) {
                process.destroyForcibly()
                process.waitFor(WAIT, TimeUnit.MILLISECONDS)
            }
            running = null
        }

        private fun answers(): Boolean =
            run("status").let { (status, output) ->
                status == 0 &&
                    runCatching {
                            RiverPilotJson.parseToJsonElement(output)
                                .jsonObject["running"]
                                ?.jsonPrimitive
                                ?.content == "true"
                        }
                        .getOrDefault(false)
            }

        private fun run(vararg args: String): Pair<Int, String> {
            val process = process(checkNotNull(binary), *args).redirectErrorStream(true).start()
            process.outputStream.close()
            val output = process.inputStream.bufferedReader().readText()
            check(process.waitFor(WAIT, TimeUnit.MILLISECONDS)) {
                "river-pilot-daemon ${args.joinToString(" ")} did not finish"
            }
            return process.exitValue() to output
        }

        fun cli(vararg args: String): String {
            val (status, output) = run(*args)
            check(status == 0) { "river-pilot-daemon ${args.joinToString(" ")} failed: $output" }
            return output
        }

        /** The updated daemon's phones, from `phones --json`. */
        fun phones(): List<JsonObject> = status().getValue("phones").jsonArray.map { it.jsonObject }

        fun status(): JsonObject = RiverPilotJson.parseToJsonElement(cli("phones", "--json")).jsonObject

        fun endpointId(): String = status().getValue("endpoint").jsonObject.string("id")

        /** The older daemon's phones, from `phones status --json`. */
        fun olderPhones(): List<JsonObject> =
            RiverPilotJson.parseToJsonElement(cli("phones", "status", "--json"))
                .jsonObject
                .getValue("phones")
                .jsonArray
                .map { it.jsonObject }

        /**
         * What the phones' move writes on the updated daemon's first start, written before it: its
         * Iroh settings, and the marker the move leaves beside them (`connections.moved`), so the
         * daemon serves the phones paired before over `wss://` as a moved computer does. The
         * settings are the ones a user chooses after the move, so the daemon never takes the public
         * relays and lookup the move itself would turn on: loopback only, no relay, no lookup.
         */
        fun connections() {
            File(config, "connections.toml")
                .writeText(
                    "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 0\n"
                )
            File(config, "connections.moved")
                .writeText("connections.toml was moved here from phones.toml by a River Pilot update.\n")
        }

        /**
         * `river-pilot-daemon pair --json`, which prints each change of its code and takes Allow or Deny.
         */
        fun pairing(): Pairing =
            Pairing(
                process(checkNotNull(binary), "pair", "--json")
                    .redirectError(File(home, "pair-${System.nanoTime()}.log"))
                    .start()
            )

        override fun close() {
            try {
                stop()
            } finally {
                home.deleteRecursively()
            }
        }
    }

    private class Pairing(private val process: Process) : AutoCloseable {
        private val lines = LinkedBlockingQueue<JsonObject>()
        private val printed: MutableList<String> = Collections.synchronizedList(mutableListOf())
        private val stdin = process.outputStream.bufferedWriter()

        init {
            Thread {
                    process.inputStream.bufferedReader().forEachLine { line ->
                        printed.add(line)
                        runCatching { RiverPilotJson.parseToJsonElement(line).jsonObject }
                            .getOrNull()
                            ?.let(lines::add)
                    }
                }
                .apply { isDaemon = true }
                .start()
        }

        val offer: JsonObject = next()

        fun next(): JsonObject =
            lines.poll(WAIT, TimeUnit.MILLISECONDS)
                ?: fail(
                    "pair --json printed nothing more (${if (process.isAlive) "still running" else "exited ${process.exitValue()}"}); it printed ${printed.toList()}"
                )

        fun until(state: String): JsonObject {
            while (true) {
                val line = next()
                if (line["state"]?.jsonPrimitive?.content == state) return line
            }
        }

        fun answer(answer: String) {
            stdin.write("$answer\n")
            stdin.flush()
        }

        override fun close() {
            runCatching { stdin.close() }
            if (!process.waitFor(WAIT, TimeUnit.MILLISECONDS)) process.destroy()
        }
    }

    /** A phone: the kit as the app wires it, with software keys. */
    private class Phone : AutoCloseable {
        private val key = SoftwareDeviceKey()
        private val keys =
            Files.createTempDirectory(Path.of("/tmp"), "river-pilot-android-e2e-phone.").toFile()
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val events: MutableList<DirectLink.Event> = Collections.synchronizedList(mutableListOf())
        private val states: MutableList<ConnectionState> =
            Collections.synchronizedList(mutableListOf())
        private val started = System.nanoTime()

        /** Each state the client went through, with when (ms since the phone started). */
        val timeline: MutableList<String> = Collections.synchronizedList(mutableListOf())

        private fun at(): Long = (System.nanoTime() - started) / 1_000_000

        val iroh =
            IrohEndpoints(
                { slot ->
                    TransportKeyFile(File(keys, slot), SoftwareSecretWrap()) {
                        newTransportSecret()
                    }
                },
                { key },
            ) { secret, signer ->
                PhoneClient(
                    secret,
                    signer,
                    DeviceInfo(Platform.ANDROID, MODEL, OS, APP_VERSION),
                    EndpointConfig(portMapping = false),
                )
            }

        /** A bare endpoint of the library for this phone, for a dial the kit does not make. */
        val client: PhoneClient by lazy {
            PhoneClient(
                newTransportSecret(),
                DeviceKeySigner(key),
                DeviceInfo(Platform.ANDROID, MODEL, OS, APP_VERSION),
                EndpointConfig(portMapping = false),
            )
        }

        /** The River Pilot instances this phone dialled over Iroh, whose endpoints end with it. */
        private val dialled: MutableSet<String> = Collections.synchronizedSet(mutableSetOf())

        val direct =
            DirectLink(
                null,
                { address ->
                    when (address) {
                        is RiverPilotAddress.Pinned ->
                            PinnedRoute(
                                address,
                                OkHttpWebSocketOpener(certificatePin = address.pin),
                            ) {
                                key
                            }
                        is RiverPilotAddress.Iroh ->
                            iroh.route(address).also { dialled.add(address.endpointId) }
                    }
                },
                events = { events.add(it) },
            )

        val relay =
            RelayClient(
                "wss://river-pilot.invalid/client",
                direct,
                Dispatchers.Default.limitedParallelism(1),
                TIMING,
            )

        fun start() {
            scope.launch {
                for (update in relay.updates) {
                    if (update is RelayUpdate.State) {
                        states.add(update.state)
                        timeline.add("${at()} ${update.state}")
                    }
                }
            }
            runBlocking { relay.start() }
        }

        /** The user's Cancel while waiting for Allow, as the app does it. */
        fun cancelPairing() {
            direct.cancelPairing()
            runBlocking { relay.reconnectNow(fresh = true) }
        }

        val state: ConnectionState?
            get() = synchronized(states) { states.lastOrNull() }

        val open: Boolean
            get() = state == ConnectionState.Open

        /** The digits the phone shows while the computer asks for Allow. */
        val digits: String?
            get() =
                synchronized(events) {
                    events.filterIsInstance<DirectLink.Event.Confirm>().lastOrNull()?.digits
                }

        /** The pairing as the app would save it now. */
        val saved: DirectPairing?
            get() =
                synchronized(events) {
                    events
                        .mapNotNull {
                            when (it) {
                                is DirectLink.Event.Paired -> it.pairing
                                is DirectLink.Event.Updated -> it.pairing
                                else -> null
                            }
                        }
                        .lastOrNull()
                }

        fun snapshot(host: String): JsonObject = runBlocking {
            withTimeout(WAIT) {
                    relay.call(host, "snapshot", buildJsonObject { put("retired", false) })
                }
                .jsonObject
        }

        /**
         * Calls one after another while `body` waits, once the phone is open. None may fail or be
         * turned away: a swap of connections neither drops a call in flight nor refuses one made
         * while it swaps. One turned away is counted in [turnedAway].
         */
        fun <T> callsThrough(host: String, body: () -> T): T {
            eventually("open", MOVE) { open }
            val awayBefore = turnedAway.size
            val calls = java.util.concurrent.atomic.AtomicInteger()
            val failures = Collections.synchronizedList(mutableListOf<String>())
            val calling =
                scope.launch {
                    while (true) {
                        try {
                            withTimeout(WAIT) {
                                relay.call(
                                    host,
                                    "snapshot",
                                    buildJsonObject { put("retired", false) },
                                )
                            }
                            calls.incrementAndGet()
                        } catch (stopped: kotlinx.coroutines.CancellationException) {
                            throw stopped
                        } catch (away: RelayError.NotConnected) {
                            turnedAway.add(at())
                            eventuallySuspending { open }
                        } catch (failure: Throwable) {
                            failures.add("${at()} $failure")
                            eventuallySuspending { open }
                        }
                    }
                }
            try {
                val result = body()
                val before = calls.get()
                eventually("a call goes through after") { calls.get() > before }
                return result
            } finally {
                runBlocking { calling.cancelAndJoinQuietly() }
                assertEquals(
                    emptyList(),
                    failures.toList(),
                    "no call that was sent failed; states ${timeline.toList()}",
                )
                assertEquals(
                    emptyList(),
                    turnedAway.drop(awayBefore),
                    "no call was turned away; states ${timeline.toList()}",
                )
            }
        }

        /** When calls were turned away as not connected (ms since the phone started). */
        val turnedAway: MutableList<Long> = Collections.synchronizedList(mutableListOf())

        private suspend fun eventuallySuspending(done: () -> Boolean) {
            while (!done()) kotlinx.coroutines.delay(20)
        }

        fun <T : Any> waitFor(what: String, wait: Long = WAIT, value: () -> T?): T {
            val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(wait)
            while (true) {
                value()?.let {
                    return it
                }
                if (System.nanoTime() > deadline)
                    fail(
                        "$what: not within ${wait / 1000} s; events ${events.toList()}, states ${states.toList()}"
                    )
                Thread.sleep(50)
            }
        }

        fun eventually(what: String, wait: Long = WAIT, done: () -> Boolean) {
            waitFor(what, wait) { if (done()) Unit else null }
        }

        override fun close() {
            runBlocking { relay.close() }
            scope.cancel()
            for (endpoint in dialled.toList()) iroh.release(endpoint)
            runCatching { client.shutdown() }
            keys.deleteRecursively()
        }

        companion object {
            const val MODEL = "Pixel E2E"
            const val OS = "Android 16"
            const val APP_VERSION = "e2e"

            /** Quick retries, so a restart costs the test little. */
            val TIMING = RelayTiming(firstBackoff = 200, maxBackoff = 1_000)
        }
    }

    private companion object {
        /** The tests' own bound on a hang, far above what any step needs. */
        const val WAIT = 30_000L

        /** The bound on a move or a fallback, which waits for Iroh to find no path first. */
        const val MOVE = 120_000L
    }
}

private fun JsonObject.string(key: String): String = getValue(key).jsonPrimitive.content

private suspend fun kotlinx.coroutines.Job.cancelAndJoinQuietly() {
    cancel()
    join()
}
