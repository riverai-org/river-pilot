package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedsList
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RuntimeEvent
import ai.river.pilot.kit.SnapshotReducer
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.decode
import ai.river.pilot.kit.toJson
import android.app.Application
import androidx.activity.ComponentDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.hapticfeedback.HapticFeedback
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.Density
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.io.File
import java.util.concurrent.LinkedBlockingQueue
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.After
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.robolectric.RuntimeEnvironment
import org.robolectric.shadows.ShadowDialog
import org.robolectric.shadows.ShadowLooper

abstract class RiverPilotJourneyBase {
    @get:Rule val compose = createComposeRule()
    protected lateinit var host: MobileFixtureHost
    protected val fontScale = mutableFloatStateOf(1f)

    protected val haptics = mutableListOf<HapticFeedbackType>()
    private val feedback =
        object : HapticFeedback {
            override fun performHapticFeedback(hapticFeedbackType: HapticFeedbackType) {
                haptics.add(hapticFeedbackType)
            }
        }

    protected var surfaceLuminance = 1f

    protected lateinit var relay: RelayClient
    private val currentModel = mutableStateOf<AppModel?>(null)
    protected var model: AppModel
        get() = checkNotNull(currentModel.value) { "connect() must run before accessing model" }
        set(value) {
            currentModel.value = value
        }

    private val openedRelays = LinkedHashSet<RelayClient>()
    private val openedModels = LinkedHashSet<AppModel>()

    protected val usageEvents = mutableListOf<UsageEvent>()

    protected fun connect(
        newThreads: Boolean = true,
        followUpQuestion: String? = null,
        owner: LifecycleOwner? = null,
        commands: Boolean = false,
        steers: Boolean = true,
        placementEdits: Boolean = true,
        captureUsage: Boolean = false,
    ) {
        host = MobileFixtureHost(newThreads, followUpQuestion, commands, steers, placementEdits)
        val url = "wss://127.0.0.1/client"
        relay =
            RelayClient(url, { host }, Dispatchers.Default.limitedParallelism(1))
                .also(openedRelays::add)
        // Paired with the fixture's Mac, so the app shows its threads rather than the pairing
        // screen.
        PairingPreferences(RuntimeEnvironment.getApplication())
            .save(DirectPairing(url, ByteArray(32), host.id, "Fixture Mac", "phone"))
        compose.runOnUiThread {
            val started =
                AppModel(
                        RuntimeEnvironment.getApplication(),
                        relay,
                        createUsage = { UsageSink { usageEvents.add(it) } },
                    )
                    .also(openedModels::add)
            started.store.start()
            if (captureUsage) started.foregrounded()
            model = started
        }
        compose.setContent {
            val density = LocalDensity.current.density
            CompositionLocalProvider(
                LocalDensity provides Density(density, fontScale.floatValue),
                LocalHapticFeedback provides feedback,
                LocalLifecycleOwner provides (owner ?: LocalLifecycleOwner.current),
            ) {
                RiverPilotTheme {
                    val surface = MaterialTheme.colorScheme.surface
                    SideEffect { surfaceLuminance = surface.luminance() }
                    currentModel.value?.let { RootScreen(it) }
                }
            }
        }
        settled { model.store.host(host.id)?.let { it.snapshot != null && !it.syncing } == true }
    }

    /**
     * Opens the new-message sheet, types `text`, closes it by `dismiss`, and opens it again once
     * the draft is saved and its editor let go, so the draft reopens from the phone's storage.
     */
    protected fun dismissedNewMessage(text: String, dismiss: () -> Unit): String {
        val field = compose.onNodeWithTag("new-message-text")
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        field.performTextInput(text)
        settled { model.messageDraft(null).text == text }
        val editor = model.messageDraft(null)
        dismiss()
        waitFor("new-message-text", present = false)
        settled { !editor.retainingText }
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        assertNotSame(editor, model.messageDraft(null))
        return model.messageDraft(null).text
    }

    protected fun backOnTheSheet() =
        compose.runOnIdle {
            (ShadowDialog.getShownDialogs().last { it.isShowing } as ComponentDialog)
                .onBackPressedDispatcher
                .onBackPressed()
        }

    protected fun newMessageDraftFile() =
        File(
                (RuntimeEnvironment.getApplication() as Application).noBackupFilesDir,
                "river-pilot-drafts",
            )
            .walk()
            .singleOrNull { it.name == "new-message" }

    protected fun open(thread: String): ThreadKey {
        val key = ThreadKey(host.id, thread)
        compose.runOnIdle { model.open(key) }
        settled { model.store.transcript(key).loaded && model.messageDraft(key).ready }
        return key
    }

    /**
     * Waits for `condition`, flushing pending recompositions, snapshot notifications, and
     * main-looper work meanwhile.
     *
     * Robolectric's looper reset between tests can clear an unrun `GlobalSnapshotManager`
     * trampoline on `AndroidUiDispatcher.Main` while leaving its static dispatch flag set, so
     * calling `Snapshot.sendApplyNotifications()` here ensures Compose observes state writes even
     * when the trampoline is no longer reposting.
     */
    protected fun settled(
        description: String? = null,
        timeoutMillis: Long = 10_000,
        condition: () -> Boolean,
    ) {
        compose.waitForIdle()
        val poll: () -> Boolean = {
            ShadowLooper.idleMainLooper()
            Snapshot.sendApplyNotifications()
            condition()
        }
        if (description == null) compose.waitUntil(timeoutMillis, poll)
        else compose.waitUntil(description, timeoutMillis, poll)
    }

    /**
     * Reloads `key`'s host and waits for that reload itself: its new snapshot, and the transcript
     * loaded again from it with nothing still loading. A wait for what the page says can end on the
     * load opening the thread began, and the reload then lands mid-test: a "Load earlier" tapped
     * while it runs is disabled or meets a transcript of the snapshot before, and reads nothing.
     */
    protected fun resynced(key: ThreadKey) {
        val before = model.store.host(key.host)!!.syncGeneration
        compose.runOnUiThread { model.store.resync(key.host) }
        settled {
            val generation = model.store.host(key.host)?.syncGeneration ?: before
            val transcript = model.store.transcript(key)
            generation > before &&
                transcript.generation == generation &&
                transcript.loaded &&
                !transcript.loading
        }
    }

    /** Waits for the action a tap sent, by its name. */
    protected fun acted(name: String): JsonObject {
        settled { host.acted(name) != null }
        return checkNotNull(host.acted(name))
    }

    protected fun text(action: JsonObject, field: String) =
        action.getValue(field).jsonPrimitive.content

    protected fun waitFor(tag: String, present: Boolean = true) = settled {
        compose.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() == present
    }

    protected fun edits() = host.actions.filter { text(it, "action") == "edit_queued" }

    /**
     * Models a graceful process restart: flushes and awaits pending draft work before closing the
     * previous model and bringing up a fresh [AppModel] with the saved navigation state.
     */
    protected fun recreateModel(nextHost: MobileFixtureHost) {
        val previous = model
        val previousRelay = relay
        val url = previousRelay.url
        val app = RuntimeEnvironment.getApplication() as Application
        val navigation = previous.saveNavigation()
        // Flush and await every pending draft write before closing the old AppModel so the
        // recreated process reads settled on-disk files instead of racing an in-flight `.writing`
        // rename.
        compose.runOnIdle { previous.messageDrafts.flushSaves() }
        settled { !previous.messageDrafts.hasPendingWork }
        runBlocking {
            previous.close()
            previousRelay.close()
        }
        openedModels.remove(previous)
        openedRelays.remove(previousRelay)
        host = nextHost
        relay =
            RelayClient(url, { host }, Dispatchers.Default.limitedParallelism(1))
                .also(openedRelays::add)
        compose.runOnUiThread {
            val recreated = AppModel(app, relay).also(openedModels::add)
            recreated.restoreNavigation(navigation)
            recreated.store.start()
            model = recreated
        }
        compose.waitForIdle()
    }

    protected fun restartInSettings(nextHost: MobileFixtureHost) {
        compose.runOnIdle { model.showSettings = true }
        recreateModel(nextHost)
        settled { model.store.host(host.id)?.hasCurrentSnapshot == true }
    }

    @After
    fun disconnect() {
        currentModel.value?.let(openedModels::add)
        if (::relay.isInitialized) openedRelays.add(relay)
        runBlocking {
            for (opened in openedModels) opened.close()
            for (opened in openedRelays) opened.close()
        }
        openedModels.clear()
        openedRelays.clear()
        currentModel.value = null
        ShadowLooper.idleMainLooper()
        clearPictureCache()
    }

    protected fun openInbox() {
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()
    }

    /** Accessibility uses touch bounds, which can be larger than the painted icon button. */
    protected fun accessibleTarget(node: SemanticsNodeInteraction) {
        node.assertIsDisplayed().assertHasClickAction()
        val target = node.fetchSemanticsNode()
        val root = generateSequence(target) { it.parent }.last().boundsInRoot
        val visible = target.touchBoundsInRoot.intersect(root)
        val minimum = 48f * compose.density.density
        assertTrue(
            "Visible touch target ${visible.size}, expected 48dp in each direction",
            visible.width + 0.5f >= minimum && visible.height + 0.5f >= minimum,
        )
    }
}

/** One Mac from the Rust-generated mobile fixtures answering an in-process relay connection. */
class MobileFixtureHost(
    private val newThreads: Boolean,
    followUpQuestion: String?,
    private val commands: Boolean = false,
    private val steers: Boolean = true,
    private val placementEdits: Boolean = true,
) : WebSocketConnection {
    private fun fixture(name: String): JsonObject =
        RiverPilotJson.parseToJsonElement(
                File(System.getProperty("riverPilot.fixtures"), name).readText()
            )
            .jsonObject

    private val frames = Channel<String>(Channel.UNLIMITED)
    val answers = LinkedBlockingQueue<JsonObject>()
    @Volatile var rejectAnswer = false
    val sends = LinkedBlockingQueue<JsonObject>()
    val creations = LinkedBlockingQueue<JsonObject>()
    /**
     * Answers the next `create_thread` as a failure after taking it, as an answer that was lost.
     */
    @Volatile var loseNextCreation = false
    val approvals = LinkedBlockingQueue<JsonObject>()
    val readChanges = LinkedBlockingQueue<Boolean>()

    /** Every action a test's taps sent, as the host would parse it. */
    val actions = LinkedBlockingQueue<JsonObject>()
    /** Every `(hostId, action)` sent via `act`, so multi-host tests can verify routing. */
    val actionCalls = LinkedBlockingQueue<Pair<String, JsonObject>>()
    /** Optional per-host snapshot transform `(hostId, baseSnapshot) -> snapshot`. */
    @Volatile var snapshotOverride: ((String, JsonObject) -> JsonObject)? = null
    @Volatile var replyToCommand: ((String, JsonObject) -> JsonElement)? = null
    /** Return null to use the fixture's normal reply. */
    @Volatile
    var replyToCall: (suspend (host: String, call: String, args: JsonObject) -> JsonElement?)? =
        null
    val imageReads = LinkedBlockingQueue<JsonObject>()
    val bodyReads = LinkedBlockingQueue<JsonObject>()

    fun publishThread(threadId: String, thread: JsonObject) =
        publish(
            buildJsonObject {
                put("kind", "thread")
                put("threadId", threadId)
                put("thread", thread)
            }
        )

    fun publishApproval(thread: String) =
        publishToolHeader(
            ai.river.pilot.kit.Item(
                id = "another",
                threadId = thread,
                kind = ai.river.pilot.kit.ItemKind.Approval,
                seq = 110,
                at = "2031-05-03T01:00:00Z",
                state = ai.river.pilot.kit.ItemState.Pending,
                text = "Inspect the build log",
            )
        )

    fun publishToolHeader(item: ai.river.pilot.kit.Item) =
        publish(
            buildJsonObject {
                put("kind", "item")
                put("threadId", item.threadId)
                put("item", item.toJson())
            }
        )

    fun finishBody(text: String, next: Int?, bytes: Int = 6) = runBlocking {
        val frame = bodyReads.last()
        val args = frame.getValue("args").jsonObject
        answer(
            frame,
            buildJsonObject {
                put("itemId", args.getValue("itemId"))
                put("offset", args.getValue("offset"))
                put("bytes", bytes)
                put("hash", "same-body")
                put("text", text)
                if (next != null) put("next", next)
            },
        )
    }

    /** This computer's Needs you list, as `needs` serves it. */
    @Volatile var needs = emptyList<Need>()
    /** How many items the computer says it has; more than `needs` when it cut the list. */
    @Volatile var needsTotal: Int? = null
    /** Another name for the second computer: two computers can share one. */
    @Volatile var secondName: String? = null
    /** A read, retired thread the computer sends as a title alone, without its row. */
    @Volatile var retiredTitle: Pair<String, String>? = null

    fun acted(name: String): JsonObject? =
        actions.firstOrNull { it.getValue("action").jsonPrimitive.content == name }

    val heldMarks = LinkedBlockingQueue<JsonObject>()
    val heldNeeds = LinkedBlockingQueue<JsonObject>()
    val heldTranscriptPages = LinkedBlockingQueue<Pair<JsonObject, JsonElement>>()
    @Volatile var holdNeeds = false
    @Volatile var turns = false
    @Volatile var holdTranscriptPages = false
    @Volatile var transcriptPages: ((JsonObject) -> JsonElement)? = null
    @Volatile var holdSecondSnapshot = false
    @Volatile var holdSecondDashboard = false
    @Volatile var holdMarkUnread = false
    @Volatile
    var prTitle = "Add integration coverage"
        private set

    private val macs = fixture("relay_hosts.json").getValue("hosts").jsonArray
    private val mac = macs.first()
    val id = mac.jsonObject.getValue("id").jsonPrimitive.content
    val secondHost = macs[1].jsonObject.getValue("id").jsonPrimitive.content
    @Volatile
    private var snapshot =
        fixture("result_snapshot.json").getValue("result").jsonObject.let { original ->
            if (followUpQuestion == null) return@let original
            val items =
                original.getValue("items").jsonArray.map { entry ->
                    val item = entry.jsonObject
                    if (item.getValue("kind").jsonPrimitive.content != "question") return@map item
                    val request = item.getValue("request").jsonObject
                    val questions =
                        request.getValue("questions").jsonArray +
                            buildJsonObject {
                                put("id", "q2")
                                put("question", followUpQuestion)
                            }
                    JsonObject(
                        item +
                            ("request" to
                                JsonObject(request + ("questions" to JsonArray(questions))))
                    )
                }
            JsonObject(original + ("items" to JsonArray(items)))
        }
    val runningThread =
        snapshot
            .getValue("threads")
            .jsonArray
            .map { it.jsonObject }
            .first { it.getValue("status").jsonPrimitive.content == "running" }
            .getValue("id")
            .jsonPrimitive
            .content
    private val question =
        snapshot
            .getValue("items")
            .jsonArray
            .map { it.jsonObject }
            .first { it.getValue("kind").jsonPrimitive.content == "question" }
    val approvalThread =
        snapshot
            .getValue("items")
            .jsonArray
            .map { it.jsonObject }
            .first { it.getValue("kind").jsonPrimitive.content == "approval" }
            .getValue("threadId")
            .jsonPrimitive
            .content
    val waitingThread = question.getValue("threadId").jsonPrimitive.content
    val waitingTitle =
        snapshot
            .getValue("threads")
            .jsonArray
            .map { it.jsonObject }
            .first { it.getValue("id").jsonPrimitive.content == waitingThread }
            .getValue("title")
            .jsonPrimitive
            .content

    init {
        publishMacs(includeSecond = false)
    }

    fun changePullRequestTitle(value: String) {
        prTitle = value
        frames
            .trySend(
                buildJsonObject {
                        put("type", "event")
                        put("host", id)
                        put("event", "river-pilot-changed")
                        put("payload", JsonObject(emptyMap()))
                    }
                    .toString()
            )
            .getOrThrow()
    }

    fun publishMacs(includeSecond: Boolean) {
        frames
            .trySend(
                buildJsonObject {
                        put("type", "hosts")
                        val named =
                            macs.mapIndexed { index, entry ->
                                if (index == 0 || secondName == null) entry
                                else
                                    JsonObject(
                                        entry.jsonObject + ("name" to JsonPrimitive(secondName))
                                    )
                            }
                        put(
                            "hosts",
                            if (includeSecond) JsonArray(named) else JsonArray(listOf(mac)),
                        )
                    }
                    .toString()
            )
            .getOrThrow()
    }

    fun publishOffline() {
        frames
            .trySend(
                buildJsonObject {
                        put("type", "hosts")
                        put("hosts", JsonArray(emptyList()))
                    }
                    .toString()
            )
            .getOrThrow()
    }

    override suspend fun receive(): String = frames.receive()

    override suspend fun ping() = Unit

    override fun close() {
        frames.close()
    }

    private fun publish(payload: JsonObject, event: String = "river-pilot-event") {
        frames
            .trySend(
                buildJsonObject {
                        put("type", "event")
                        put("host", id)
                        put("event", event)
                        put("payload", payload)
                    }
                    .toString()
            )
            .getOrThrow()
    }

    private fun row(thread: String) =
        snapshot
            .getValue("threads")
            .jsonArray
            .map { it.jsonObject }
            .single { it.getValue("id").jsonPrimitive.content == thread }

    /** Replaces the list and tells the phone to read it again, as the host does on a change. */
    fun publishNeeds(list: List<Need>) {
        needs = list
        publish(JsonObject(emptyMap()), "river-pilot-needs-changed")
    }

    fun publishError(thread: String, item: String, text: String, seq: Int) =
        publish(
            buildJsonObject {
                put("kind", "item")
                put("threadId", thread)
                put(
                    "item",
                    buildJsonObject {
                        put("id", item)
                        put("threadId", thread)
                        put("seq", seq)
                        put("kind", "error")
                        put("state", "complete")
                        put("text", text)
                    },
                )
            }
        )

    fun publishStatus(thread: String, status: ThreadStatus) =
        publish(
            buildJsonObject {
                put("kind", "status")
                put("threadId", thread)
                put("status", RiverPilotJson.encodeToJsonElement(ThreadStatus.serializer(), status))
            }
        )

    fun publishUnread(thread: String, unread: Boolean) =
        publish(
            buildJsonObject {
                put("kind", "thread")
                put("threadId", thread)
                put("thread", JsonObject(row(thread) + ("unread" to JsonPrimitive(unread))))
            }
        )

    fun deliverQueued(thread: String, request: String) {
        val remaining =
            snapshot.getValue("queued").jsonArray.filterNot {
                it.jsonObject.getValue("threadId") == JsonPrimitive(thread) &&
                    it.jsonObject.getValue("id") == JsonPrimitive(request)
            }
        snapshot = JsonObject(snapshot + ("queued" to JsonArray(remaining)))
        publish(
            buildJsonObject {
                put("kind", "queue")
                put("threadId", thread)
                put(
                    "queued",
                    JsonArray(
                        remaining.filter {
                            it.jsonObject.getValue("threadId") == JsonPrimitive(thread)
                        }
                    ),
                )
            }
        )
    }

    fun removeThread(thread: String, announce: Boolean = true) {
        val deletion = RuntimeEvent("threadDeleted", thread, deleted = true)
        snapshot = SnapshotReducer.apply(snapshot.decode(), deletion).toJson().jsonObject
        if (announce) publish(deletion.toJson().jsonObject)
    }

    fun resolveRequest(id: String) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val resolved = JsonObject(original.jsonObject + ("state" to JsonPrimitive("resolved")))
        snapshot =
            JsonObject(
                snapshot +
                    ("items" to JsonArray(items.map { if (it == original) resolved else it }))
            )
        publish(
            buildJsonObject {
                put("kind", "item")
                put("threadId", resolved.getValue("threadId"))
                put("item", resolved)
            }
        )
    }

    /** The pending approval's text, as the computer first lists it. */
    val approvalText =
        snapshot
            .getValue("items")
            .jsonArray
            .map { it.jsonObject }
            .first { it.getValue("kind").jsonPrimitive.content == "approval" }
            .getValue("text")
            .jsonPrimitive
            .content

    /** Lists request `id` again with `text`, marked cut short at `textBytes` when that is given. */
    fun cutRequest(id: String, text: String, textBytes: Long?) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val fields = original.jsonObject - "textBytes" + ("text" to JsonPrimitive(text))
        val item =
            JsonObject(
                if (textBytes == null) fields
                else fields + ("textBytes" to JsonPrimitive(textBytes))
            )
        snapshot =
            JsonObject(
                snapshot + ("items" to JsonArray(items.map { if (it == original) item else it }))
            )
        publish(
            buildJsonObject {
                put("kind", "item")
                put("threadId", item.getValue("threadId"))
                put("item", item)
            }
        )
    }

    /**
     * Lists request `id` again with `text`, without telling the phone: it reads it at its next
     * snapshot.
     */
    fun relist(id: String, text: String) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val item = JsonObject(original.jsonObject - "textBytes" + ("text" to JsonPrimitive(text)))
        snapshot =
            JsonObject(
                snapshot + ("items" to JsonArray(items.map { if (it == original) item else it }))
            )
    }

    /** Takes request `id` off the list and serves it, cut short, only on transcript pages. */
    fun listOnlyOnPages(id: String, text: String, textBytes: Long) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        pageOnly =
            JsonObject(
                original.jsonObject +
                    ("text" to JsonPrimitive(text)) +
                    ("textBytes" to JsonPrimitive(textBytes))
            )
        snapshot = JsonObject(snapshot + ("items" to JsonArray(items.filter { it != original })))
    }

    /** While set, this computer's snapshot answers wait for `releaseSnapshots`. */
    @Volatile var holdSnapshots = false
    private val heldSnapshots = ArrayDeque<JsonObject>()

    fun releaseSnapshots() {
        val held =
            synchronized(heldSnapshots) {
                holdSnapshots = false
                heldSnapshots.toList().also { heldSnapshots.clear() }
            }
        for (frame in held) {
            frames
                .trySend(
                    buildJsonObject {
                            put("type", "result")
                            put("host", frame.getValue("host"))
                            put("id", frame.getValue("id"))
                            put("result", snapshotResult())
                        }
                        .toString()
                )
                .getOrThrow()
        }
    }

    private fun snapshotResult(): JsonObject {
        val supported =
            (snapshot.getValue("capabilities").jsonObject - "placementUndo").let {
                if (turns) it + ("turns" to JsonPrimitive(true)) + ("items" to JsonPrimitive(true))
                else it - "turns" - "items"
            }
        val capabilities =
            (if (commands) supported else supported - "commands")
                .let { if (steers) it else it - "steers" }
                .let { if (placementEdits) it else it - "placementEdits" }
        val titles =
            retiredTitle
                ?.let { (id, title) ->
                    mapOf("retiredTitles" to buildJsonObject { put(id, title) })
                }
                .orEmpty()
        return JsonObject(
            snapshot +
                ("capabilities" to
                    JsonObject(if (newThreads) capabilities else capabilities - "newThreads")) +
                titles
        )
    }

    @Volatile private var pageOnly: JsonObject? = null
    @Volatile
    var snapshotReads = 0
        private set

    fun failHeldNeeds() = answer(heldNeeds.remove(), "needs list unavailable")

    fun finishApproval() = answer(approvals.element())

    fun finishMark(error: String? = null) = answer(heldMarks.remove(), error)

    fun failTranscriptPage() = answer(heldTranscriptPages.remove().first, "page unavailable")

    fun releaseTranscriptPage() {
        val (frame, result) = heldTranscriptPages.remove()
        frames
            .trySend(
                buildJsonObject {
                        put("type", "result")
                        put("host", id)
                        put("id", frame.getValue("id"))
                        put("result", result)
                    }
                    .toString()
            )
            .getOrThrow()
    }

    private fun answer(frame: JsonObject, error: String? = null) {
        frames
            .trySend(
                buildJsonObject {
                        put("type", if (error == null) "result" else "error")
                        put("host", id)
                        put("id", frame.getValue("id"))
                        if (error == null) put("result", JsonObject(emptyMap()))
                        else put("error", error)
                    }
                    .toString()
            )
            .getOrThrow()
    }

    fun publishItem(
        thread: String,
        item: String,
        kind: String,
        text: String,
        seq: Int,
        at: String? = null,
        answers: String? = null,
    ) =
        publish(
            buildJsonObject {
                put("kind", "item")
                put("threadId", thread)
                put(
                    "item",
                    buildJsonObject {
                        put("id", item)
                        put("threadId", thread)
                        put("seq", seq)
                        if (at != null) put("at", at)
                        if (answers != null) put("answers", answers)
                        put("kind", kind)
                        put("display", "reply")
                        put("state", "complete")
                        put("text", text)
                    },
                )
            }
        )

    override suspend fun send(text: String) {
        val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
        val args = frame.getValue("args").jsonObject
        val call = frame.getValue("call").jsonPrimitive.content
        replyToCall?.invoke(frame.getValue("host").jsonPrimitive.content, call, args)?.let {
            return answer(frame, it)
        }
        val result: JsonElement =
            when (call) {
                "snapshot" -> {
                    val targetHost = frame.getValue("host").jsonPrimitive.content
                    if (holdSecondSnapshot && targetHost != id) return
                    if (targetHost == id) {
                        synchronized(heldSnapshots) {
                            snapshotReads++
                            if (holdSnapshots) {
                                heldSnapshots.add(frame)
                                return
                            }
                        }
                    }
                    val base = snapshotResult()
                    snapshotOverride?.invoke(targetHost, base) ?: base
                }
                "plans" -> JsonArray(emptyList())
                "read_brief" -> {
                    val brief = buildJsonObject {
                        put("id", "summary")
                        put("title", "Review summary")
                        put("revision", 1)
                        put("threadId", runningThread)
                        put("at", "2026-12-01T10:00:00Z")
                        if (args.containsKey("id")) put("text", "Review notes")
                    }
                    if (args.containsKey("id")) brief
                    else buildJsonObject { put("briefs", JsonArray(listOf(brief))) }
                }
                "turns" -> buildJsonObject { put("entries", JsonArray(emptyList())) }
                "items",
                "transcript_page" -> {
                    val page =
                        transcriptPages?.invoke(args)
                            ?: buildJsonObject {
                                put("threadId", args.getValue("threadId"))
                                val listed =
                                    snapshot.getValue("items").jsonArray.filter {
                                        it.jsonObject.getValue("threadId") ==
                                            args.getValue("threadId")
                                    }
                                val extra =
                                    pageOnly?.takeIf {
                                        it.getValue("threadId") == args.getValue("threadId")
                                    }
                                put("items", JsonArray(listed + listOfNotNull(extra)))
                            }
                    if (holdTranscriptPages) {
                        heldTranscriptPages.add(frame to page)
                        return
                    }
                    page
                }
                "dashboard" ->
                    buildJsonObject {
                        if (
                            holdSecondDashboard &&
                                frame.getValue("host").jsonPrimitive.content != id
                        )
                            return
                        put(
                            "prs",
                            JsonArray(
                                listOf(
                                    buildJsonObject {
                                        put("id", "pr-check")
                                        put("url", "https://github.com/example/river-pilot/pull/12")
                                        put("number", 12)
                                        put("threadId", waitingThread)
                                        put("threadTitle", waitingTitle)
                                        put("title", prTitle)
                                        put("checks", "passed")
                                        put("reviewDecision", "APPROVED")
                                        put("state", "open")
                                        put("autoMerge", false)
                                    }
                                )
                            ),
                        )
                        put(
                            "history",
                            JsonArray(
                                listOf(
                                    buildJsonObject {
                                        put("id", "recent-result")
                                        put("threadId", runningThread)
                                        put("threadTitle", "River Pilot · Android")
                                        put("at", java.time.Instant.now().toString())
                                        put("kind", "outcome")
                                        put("text", "# Reviewed\n> the\n- **Android**\n1. layout")
                                    }
                                )
                            ),
                        )
                        put("totalPRs", 1)
                        put("moreHistory", false)
                        put("truncated", false)
                    }
                "command" -> {
                    check(commands)
                    sends.add(frame)
                    replyToCommand?.invoke(frame.getValue("host").jsonPrimitive.content, args)
                        ?: JsonObject(emptyMap())
                }
                "needs" -> {
                    if (holdNeeds) {
                        heldNeeds.add(frame)
                        return
                    }
                    NeedsList(needs, needsTotal ?: needs.size).toJson()
                }
                "models" ->
                    RiverPilotJson.parseToJsonElement(
                        """{"models":[
                    {"id":"claude-opus-5","api":"messages","owner":"anthropic","efforts":["low","medium","high","xhigh"],"contextWindows":[200000,1000000]},
                    {"id":"gpt-6-astra","api":"responses","owner":"openai","efforts":["low","medium","high","xhigh"],"contextWindows":[400000,1000000]}
                ],"errors":[],"defaultModel":"gpt-6-astra","defaultEffort":"medium"}"""
                    )
                "body" -> {
                    bodyReads.add(frame)
                    return
                }
                "read_image" -> {
                    imageReads.add(args)
                    buildJsonObject {
                        put("path", args.getValue("path"))
                        // A one-pixel PNG.
                        put(
                            "url",
                            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
                        )
                    }
                }
                "act" -> {
                    val targetHost = frame.getValue("host").jsonPrimitive.content
                    val action = args.getValue("action").jsonObject
                    actions.add(action)
                    actionCalls.add(targetHost to action)
                    val name = action.getValue("action").jsonPrimitive.content
                    // What the host does about each, so the phone follows its events and not its
                    // own tap.
                    when (name) {
                        "stop_all" ->
                            return answer(
                                frame,
                                buildJsonObject {
                                    put("stopped", 1)
                                    put("paused", 1)
                                    put("failures", JsonArray(emptyList()))
                                },
                            )
                        "resume_all" ->
                            return answer(
                                frame,
                                buildJsonObject {
                                    put("resumed", 2)
                                    put("failures", JsonArray(emptyList()))
                                },
                            )
                        "dismiss_alert" -> {
                            val alert =
                                snapshot
                                    .getValue("items")
                                    .jsonArray
                                    .map { it.jsonObject }
                                    .single { it.getValue("id") == action.getValue("item") }
                            publish(
                                buildJsonObject {
                                    put("kind", "item")
                                    put("threadId", action.getValue("id"))
                                    put(
                                        "item",
                                        JsonObject(alert + ("state" to JsonPrimitive("resolved"))),
                                    )
                                }
                            )
                        }
                        "dismiss_error" ->
                            publishStatus(
                                action.getValue("id").jsonPrimitive.content,
                                ThreadStatus.Idle,
                            )
                        "set_model" ->
                            publish(
                                buildJsonObject {
                                    val thread = action.getValue("id").jsonPrimitive.content
                                    put("kind", "thread")
                                    put("threadId", thread)
                                    put(
                                        "thread",
                                        JsonObject(
                                            row(thread) +
                                                action.filterKeys {
                                                    it in setOf("model", "effort", "contextWindow")
                                                }
                                        ),
                                    )
                                }
                            )
                        "dismiss_need",
                        "restore_need" ->
                            publishNeeds(
                                needs.map {
                                    if (it.id == action.getValue("need").jsonPrimitive.content)
                                        it.copy(dismissed = name == "dismiss_need")
                                    else it
                                }
                            )
                        "complete_need" ->
                            publishNeeds(
                                needs.filterNot {
                                    it.id == action.getValue("need").jsonPrimitive.content
                                }
                            )
                    }
                    when (name) {
                        "approve" -> {
                            approvals.add(frame)
                            return
                        }
                        "send" -> sends.add(frame)
                        "set_unread" -> {
                            val unread = action.getValue("unread").jsonPrimitive.boolean
                            readChanges.add(unread)
                            if (unread && holdMarkUnread) {
                                heldMarks.add(frame)
                                return
                            }
                            publishUnread(action.getValue("id").jsonPrimitive.content, unread)
                        }
                    }
                    JsonObject(emptyMap())
                }
                "create_thread" -> {
                    check(newThreads)
                    creations.add(frame)
                    if (loseNextCreation) {
                        loseNextCreation = false
                        answer(frame, "the answer was lost")
                        return
                    }
                    val thread = buildJsonObject {
                        put("id", args.getValue("id"))
                        put("title", args.getValue("prompt"))
                        put("cwd", "")
                        put("model", "")
                        put("placement", "active")
                        put("position", 7)
                        put("status", "idle")
                        put("unread", false)
                    }
                    frames.send(
                        buildJsonObject {
                                put("type", "event")
                                put("host", id)
                                put("event", "river-pilot-event")
                                put(
                                    "payload",
                                    buildJsonObject {
                                        put("kind", "thread")
                                        put("threadId", args.getValue("id"))
                                        put("thread", thread)
                                    },
                                )
                            }
                            .toString()
                    )
                    JsonObject(emptyMap())
                }
                "answer_question" -> {
                    answers.add(frame)
                    if (rejectAnswer) return answer(frame, "answer not accepted")
                    JsonObject(emptyMap())
                }
                else -> JsonObject(emptyMap())
            }
        answer(frame, result)
    }

    private suspend fun answer(frame: JsonObject, result: JsonElement) {
        frames.send(
            buildJsonObject {
                    put("type", "result")
                    put("host", frame.getValue("host"))
                    put("id", frame.getValue("id"))
                    put("result", result)
                }
                .toString()
        )
    }
}
