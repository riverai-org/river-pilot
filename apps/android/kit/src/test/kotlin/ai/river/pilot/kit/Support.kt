package ai.river.pilot.kit

import java.io.File
import java.io.IOException
import java.security.MessageDigest
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.plus
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

/** The JSON the Rust side wrote under `apps/ios/Fixtures`, shared with the iOS tests. */
object Fixtures {
    private val directory = File(System.getProperty("riverPilot.fixtures"))

    const val MAC = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e"
    const val MINI = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f"
    const val SHIP = "11111111-1111-4111-8111-111111111111"
    const val REVIEW = "22222222-2222-4222-8222-222222222222"
    const val JANITOR = "33333333-3333-4333-8333-333333333333"
    const val RETIRED = "44444444-4444-4444-8444-444444444444"

    fun json(name: String): JsonElement = RiverPilotJson.parseToJsonElement(File(directory, name).readText())

    fun frame(name: String): RelayToClient = RelayToClient.from(json(name))

    fun snapshot(): Snapshot = (frame("result_snapshot.json") as RelayToClient.Result).result.decode()

    /** The snapshot result as JSON. */
    fun snapshotJson(): JsonObject = json("result_snapshot.json").jsonObject.getValue("result").jsonObject

    /**
     * The snapshot of a host from before `turns`, `items` and `body`: its messages load by
     * `transcript_page`. A host that old serves none of what came later either: the Needs you
     * list, a thread's model settings, attachments, or a steer from a phone.
     */
    fun legacySnapshotJson(): JsonObject {
        val snapshot = snapshotJson()
        val capabilities = snapshot.getValue("capabilities").jsonObject - "turns" - "items" - "needs" - "modelSettings" - "attachments" - "steers"
        return JsonObject(snapshot + ("capabilities" to JsonObject(capabilities)))
    }

    fun legacySnapshot(): Snapshot = legacySnapshotJson().decode()

    /** A reply the Rust side wrote under `crates/sync/fixtures`. */
    fun sync(name: String): JsonElement =
        RiverPilotJson.parseToJsonElement(File(System.getProperty("riverPilot.syncFixtures"), name).readText())

    fun transcriptPage(): TranscriptPage = (frame("result_transcript_page.json") as RelayToClient.Result).result.decode()

    fun eventFrames(): JsonArray = json("events.json").jsonArray

    fun events(): List<RelayToClient.Event> = eventFrames().map { RelayToClient.from(it) as RelayToClient.Event }

    fun runtimeEvents(): List<RuntimeEvent> = events().filter { it.event == "river-pilot-event" }.map { it.payload.decode() }

    fun hosts(): List<HostInfo> = (frame("relay_hosts.json") as RelayToClient.Hosts).hosts
}

fun item(
    id: String,
    kind: ItemKind = ItemKind.Assistant,
    state: ItemState = ItemState.Complete,
    seq: Long? = null,
    text: String = "",
    thread: String = "t",
    from: String? = null,
    notification: Boolean? = null,
    scheduled: Boolean? = null,
    reply: Boolean? = null,
    display: String? = null,
) = Item(
    id = id,
    seq = seq,
    threadId = thread,
    kind = kind,
    text = text,
    state = state,
    display = display,
    from = from,
    notification = notification,
    scheduled = scheduled,
    reply = reply,
)

fun thread(
    id: String,
    title: String = id,
    position: Int = 0,
    placement: Placement = Placement.Active,
    status: ThreadStatus = ThreadStatus.Idle,
    unread: Boolean = false,
    warp: String? = null,
    parent: String? = null,
) = RiverPilotThread(
    id = id,
    title = title,
    cwd = "",
    model = "",
    placement = placement,
    position = position,
    status = status,
    unread = unread,
    warp = warp,
    parent = parent,
)

/**
 * A WebSocket the test drives: frames pushed with `deliver`, frames the
 * client sent recorded in `sent`, and an optional responder that answers
 * calls the way a River Pilot host would.
 */
class ScriptedSocket : WebSocketConnection {
    private val frames = Channel<String>(Channel.UNLIMITED)
    val sent = ArrayList<JsonObject>()
    var pings = 0
    var pingFails = false
    var pingStalls = false
    var closed = false
    var responder: ((JsonObject) -> JsonElement?)? = null

    override suspend fun send(text: String) {
        if (closed) throw IOException("socket closed")
        val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
        sent.add(frame)
        responder?.invoke(frame)?.let(::deliver)
    }

    /** While set, the reader of this socket, once sealed, waits for it before it ends: a slow drain. */
    var drainHeld: CompletableDeferred<Unit>? = null

    override suspend fun receive(): String {
        val next = frames.receiveCatching()
        if (next.isClosed) drainHeld?.await()
        return next.getOrThrow()
    }

    override suspend fun ping() {
        pings += 1
        if (pingFails) throw IOException("ping failed")
        if (pingStalls) awaitCancellation()
    }

    override fun seal() {
        closed = true
        frames.close(IOException("socket closed"))
    }

    override fun close() {
        seal()
        frames.cancel()
    }

    fun deliver(frame: JsonElement) {
        frames.trySend(frame.toString())
    }

    fun deliver(text: String) {
        frames.trySend(text)
    }

    /** River Pilot went away without a close handshake. */
    fun drop() {
        frames.close(IOException("connection reset"))
    }

    fun calls(name: String): List<JsonObject> = sent.filter { it["call"]?.jsonPrimitive?.content == name }

    /** As an Iroh session: QUIC keeps it alive, so the client sends it no timed pings. */
    var alive = false

    /** The peer closed it while no one read it, as a session waiting to be swapped to. */
    override var ended = false

    override val keepsItselfAlive: Boolean get() = alive

    /** Follows the phone to another network, as an Iroh session does. */
    var follows = false
    override val followsNetworkChanges: Boolean get() = follows

    /** River Pilot closed the connection, as an admitted connection reports it. */
    fun end(error: Exception) {
        frames.close(error)
    }
}

/** Hands out sockets in order; the first `failures` attempts fail to connect, and `stall` never answers. */
class ScriptedOpener(
    vararg sockets: ScriptedSocket,
) : WebSocketOpener {
    private val sockets = ArrayDeque(sockets.toList())
    val requests = ArrayList<RelayRequest>()
    var failures = 0
    var stall = false

    val attempts: Int get() = requests.size

    /** As `DirectLink` on Iroh: the opener keeps its own deadline, and the client sets none. */
    var ownDeadline = false

    override val boundsItsOwnOpens: Boolean get() = ownDeadline

    fun enqueue(socket: ScriptedSocket) {
        sockets.addLast(socket)
    }

    override suspend fun open(request: RelayRequest): WebSocketConnection {
        requests.add(request)
        if (stall) awaitCancellation()
        if (failures > 0) {
            failures -= 1
            throw IOException("cannot connect")
        }
        return sockets.removeFirstOrNull() ?: throw IOException("cannot connect")
    }
}

/**
 * Answers calls from the fixtures, as a Mac from before `turns` would: its messages load by
 * `transcript_page`. `FoldedHost` is a Mac that serves `turns`.
 */
object FakeHost {
    private val snapshot = Fixtures.legacySnapshotJson()
    private val page = Fixtures.json("result_transcript_page.json").jsonObject.getValue("result")
    val hostsFrame: JsonElement = Fixtures.json("relay_hosts.json")

    fun result(
        call: JsonObject,
        result: JsonElement,
    ): JsonObject =
        buildJsonObject {
            put("type", "result")
            put("host", call.getValue("host"))
            put("id", call.getValue("id"))
            put("result", result)
        }

    fun error(
        call: JsonObject,
        message: String,
    ): JsonObject =
        buildJsonObject {
            put("type", "error")
            put("host", call.getValue("host"))
            put("id", call.getValue("id"))
            put("error", message)
        }

    fun responder(failing: Set<String> = emptySet()): (JsonObject) -> JsonElement? =
        { frame ->
            val call = frame.getValue("call").jsonPrimitive.content
            when {
                call in failing -> error(frame, "$call failed on purpose")
                call == "snapshot" -> result(frame, snapshot)
                call == "transcript_page" -> result(frame, page)
                call in setOf("act", "answer_question", "dismiss_question") ->
                    result(frame, JsonObject(emptyMap()))
                else -> error(frame, "Unknown remote control call: $call")
            }
        }

    fun event(
        payload: JsonObject,
        host: String = Fixtures.MAC,
        event: String = "river-pilot-event",
    ): JsonObject =
        buildJsonObject {
            put("type", "event")
            put("host", host)
            put("event", event)
            put("payload", payload)
        }
}

/** A client and store on one virtual-time dispatcher, connected to a scripted socket. */
class Harness(
    scope: TestScope,
    timing: RelayTiming = RelayTiming(),
    responder: ((JsonObject) -> JsonElement?)? = FakeHost.responder(),
    /** Off by default, so a test counts only the pages it asks for; the prefetch tests turn it on. */
    prefetchLimit: Int = 0,
    storageDirectory: File? = null,
    startMillis: Long = 0L,
) {
    private val dispatcher = StandardTestDispatcher(scope.testScheduler)
    val socket = ScriptedSocket().also { it.responder = responder }
    val opener = ScriptedOpener(socket)
    val relay =
        RelayClient(
            "wss://relay.test/client",
            opener,
            dispatcher,
            timing,
            now = { scope.testScheduler.currentTime },
            jitter = { 1.0 },
        )
    val store =
        ThreadStore(
            relay,
            scope.backgroundScope + dispatcher,
            dispatcher,
            now = { startMillis + scope.testScheduler.currentTime },
            prefetchLimit = prefetchLimit,
            storageDirectory = storageDirectory,
        )

    init {
        // `runTest` runs every scheduled task before it returns, and an open client pings forever.
        scope.backgroundScope.launch(dispatcher) {
            try {
                awaitCancellation()
            } finally {
                withContext(NonCancellable) { relay.close() }
            }
        }
    }

    /** Connects and delivers the two fixture hosts, so both snapshots are loaded. */
    fun connect(scope: TestScope) {
        store.start()
        scope.runCurrent()
        socket.deliver(FakeHost.hostsFrame)
        scope.runCurrent()
    }

    fun mac(): HostState = checkNotNull(store.host(Fixtures.MAC)) { "the Mac is not listed" }
}

/**
 * A Mac that serves `turns`, `items` and `body`, as every current host does. `rows` answers a
 * `turns` call from its args, and `texts` holds each item's whole text or output, served `chunk`
 * bytes at a time. An `items` call is answered from the thread's items: the ones the newest page
 * of `rows` sums up, each run as one call per seq, then `unfolded`, the items written since the
 * rows were. `headers` answers it instead when a test needs other items.
 */
class FoldedHost(
    var snapshot: JsonObject = Fixtures.snapshotJson(),
    var rows: (JsonObject) -> JsonElement = { turns(null) },
    var headers: ((JsonObject) -> JsonElement)? = null,
    val unfolded: MutableList<JsonObject> = ArrayList(),
    val texts: MutableMap<String, String> = HashMap(),
    var chunk: Int = 60_000,
    var failing: Set<String> = emptySet(),
) : (JsonObject) -> JsonElement? {
    override fun invoke(frame: JsonObject): JsonElement? {
        val call = frame.getValue("call").jsonPrimitive.content
        val args = frame["args"]?.jsonObject ?: JsonObject(emptyMap())
        return when {
            call in failing -> FakeHost.error(frame, "$call failed on purpose")
            call == "snapshot" -> FakeHost.result(frame, snapshot)
            call == "needs" -> FakeHost.result(frame, NeedsList(emptyList()).toJson())
            call == "turns" -> FakeHost.result(frame, rows(args))
            call == "items" -> FakeHost.result(frame, headers?.invoke(args) ?: stored(args))
            call == "body" -> {
                val id = args.getValue("itemId").jsonPrimitive.content
                val whole = (texts[id] ?: return FakeHost.error(frame, "Thread has no item $id")).toByteArray(Charsets.UTF_8)
                val offset = args["offset"]?.jsonPrimitive?.content?.toInt() ?: 0
                // As the host cuts: at `chunk` bytes, moved back to the start of a character.
                var end = minOf(whole.size, offset + chunk)
                while (end < whole.size && (whole[end].toInt() and 0xC0) == 0x80) end -= 1
                val hash = MessageDigest.getInstance("SHA-256").digest(whole).joinToString("") { "%02x".format(it) }
                FakeHost.result(
                    frame,
                    buildJsonObject {
                        put("threadId", args.getValue("threadId"))
                        put("itemId", id)
                        put("bytes", whole.size)
                        put("hash", hash)
                        put("offset", offset)
                        put("text", String(whole, offset, end - offset, Charsets.UTF_8))
                        if (end < whole.size) put("next", end)
                    },
                )
            }
            call in setOf("act", "answer_question", "dismiss_question") ->
                FakeHost.result(frame, JsonObject(emptyMap()))
            else -> FakeHost.error(frame, "Unknown remote control call: $call")
        }
    }

    /** The thread's items from `from` through `through`, as `items` returns them. */
    private fun stored(args: JsonObject): JsonObject {
        val from = args.getValue("from").jsonPrimitive.content.toLong()
        val through = args.getValue("through").jsonPrimitive.content.toLong()
        val folded =
            rows(JsonObject(emptyMap())).jsonObject.getValue("entries").jsonArray.flatMap { entry ->
                entry.jsonObject.getValue("row").jsonObject.getValue("body").jsonObject.getValue("entries").jsonArray.flatMap { said ->
                    val fields = said.jsonObject
                    if (fields.getValue("kind").jsonPrimitive.content != "work") return@flatMap listOf(fields)
                    val id = fields.getValue("id").jsonPrimitive.content
                    val first = fields.getValue("seq").jsonPrimitive.content.toLong()
                    val last = fields.getValue("through").jsonPrimitive.content.toLong()
                    val unfinished = fields.getValue("unfinished").jsonPrimitive.content.toInt()
                    (first..last).map { seq ->
                        call(if (seq == first) id else "$id.$seq", seq, state = if (unfinished > 0 && seq == last) "running" else "complete")
                    }
                }
            }
        val wanted = (folded + unfolded).filter { it.getValue("seq").jsonPrimitive.content.toLong() in from..through }
        return items(null, *wanted.sortedBy { it.getValue("seq").jsonPrimitive.content.toLong() }.toTypedArray())
    }

    companion object {
        /** A `turns` reply of `rows`, newest first, with older rows before `before`. */
        fun turns(
            before: Long?,
            vararg rows: JsonObject,
        ): JsonObject =
            buildJsonObject {
                put("asOf", 480)
                put("generation", "g")
                if (before != null) put("before", before)
                put(
                    "entries",
                    JsonArray(
                        rows.map { row ->
                            buildJsonObject {
                                put("seq", 480)
                                put("tbl", "turns")
                                put("row", row)
                            }
                        },
                    ),
                )
            }

        /** One row of the fixture thread: `entries` in seq order. */
        fun row(vararg entries: JsonObject): JsonObject =
            buildJsonObject {
                put("thread_id", Fixtures.SHIP)
                put("seq", entries.first().getValue("seq"))
                put("through", entries.last()["through"] ?: entries.last().getValue("seq"))
                put("items", entries.size)
                put("shown", entries.count { it.getValue("kind").jsonPrimitive.content != "work" })
                put("body", buildJsonObject { put("entries", JsonArray(entries.toList())) })
            }

        /** A run of `events` tool calls from `seq` through `through`, named as a row names it: by its first item. */
        fun work(
            id: String,
            seq: Long,
            through: Long,
            unfinished: Int = 0,
        ): JsonObject =
            buildJsonObject {
                put("kind", "work")
                put("id", id)
                put("seq", seq)
                put("through", through)
                put("events", through - seq + 1)
                put("unfinished", unfinished)
                put("lastTool", "bash")
            }

        /** A prompt or a reply as a row carries it; `whole` is the length of a text the row cut short. */
        fun said(
            id: String,
            kind: String,
            seq: Long,
            text: String,
            state: String = "complete",
            whole: Int? = null,
            rev: Long? = null,
        ): JsonObject =
            buildJsonObject {
                put("id", id)
                put("kind", kind)
                put("seq", seq)
                put("text", text)
                put("state", state)
                if (whole != null) put("textBytes", whole)
                if (rev != null) put("rev", rev)
            }

        /** An `items` reply of `headers`. */
        fun items(
            next: Long?,
            vararg headers: JsonObject,
        ): JsonObject =
            buildJsonObject {
                put("threadId", Fixtures.SHIP)
                put("items", JsonArray(headers.toList()))
                if (next != null) put("next", next)
            }

        /** A tool call as `items` carries it: without its output, and without text once it has output. */
        fun call(
            id: String,
            seq: Long,
            state: String = "complete",
            output: Int? = null,
        ): JsonObject =
            buildJsonObject {
                put("id", id)
                put("kind", "tool")
                put("seq", seq)
                put("state", state)
                putJsonObject("tool") {
                    put("name", "bash")
                    putJsonObject("arguments") { put("command", "ls") }
                    if (output != null) put("outputBytes", output)
                }
            }
    }
}
