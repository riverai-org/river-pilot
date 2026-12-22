package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * What the phone asks of a host beyond send, stop and answer: the model, a queued message's text,
 * attachments, Stop All, and the Needs you list. `ANDROID_ACTIONS` in the host's
 * `remote_control_tests.rs` parses the same action shapes.
 */
class RemoteActionsTest {
    private val ship = ThreadKey(Fixtures.MAC, Fixtures.SHIP)

    private fun JsonObject.args(): JsonObject = getValue("args").jsonObject

    private fun parse(text: String): JsonElement = RiverPilotJson.parseToJsonElement(text)

    private fun need(
        id: String,
        kind: String = "decision",
        thread: String = Fixtures.REVIEW,
        dismissed: Boolean = false,
        question: String? = null,
        since: String = "2026-10-19T17:00:00.000Z",
        declared: String? = kind.takeIf { it == "decision" },
    ) = Need(id = id, kind = kind, declaredKind = declared, title = id, threadId = thread, since = since, dismissed = dismissed, version = "v-$id", questionId = question)

    /** A current host: the fixture snapshot, and `answers` for the calls a test is about. */
    private fun host(answers: (String, JsonObject) -> JsonElement?): (JsonObject) -> JsonElement? =
        { frame ->
            when (val call = frame.getValue("call").jsonPrimitive.content) {
                "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                else -> answers(call, frame.args())?.let { FakeHost.result(frame, it) } ?: FakeHost.responder()(frame)
            }
        }

    private fun needs(vararg needs: Need): JsonElement = NeedsList(needs.toList()).toJson()

    private fun TestScope.connected(answers: (String, JsonObject) -> JsonElement? = { call, _ -> needs().takeIf { call == "needs" } }): Harness =
        Harness(this, responder = host(answers)).also { it.connect(this) }

    @Test
    fun actionsAreWrittenAsTheHostParsesThem() {
        val written =
            listOf(
                Action.Send("t", "r", "hi", Delivery.Steer, listOf(Attachment("/a/b.png", "b.png", "image/png"))) to
                    """{"action":"send","id":"t","request":"r","prompt":"hi","skills":[],"attachments":[{"path":"/a/b.png","name":"b.png","mediaType":"image/png"}],"delivery":"steer"}""",
                Action.Send("t", "r", "hi") to """{"action":"send","id":"t","request":"r","prompt":"hi","skills":[],"attachments":[],"delivery":"queue"}""",
                Action.Resume("t", "r") to """{"action":"resume","id":"t","request":"r"}""",
                Action.SetModel("t", "gpt-6-astra", "xhigh", 1_000_000) to
                    """{"action":"set_model","id":"t","model":"gpt-6-astra","effort":"xhigh","contextWindow":1000000}""",
                Action.SetModel("t", "gpt-6-astra", "high", null) to """{"action":"set_model","id":"t","model":"gpt-6-astra","effort":"high","contextWindow":null}""",
                Action.EditQueued("t", "q", prompt = null, editing = true) to """{"action":"edit_queued","id":"t","request":"q","editing":true}""",
                Action.EditQueued("t", "q", prompt = "new", editing = false) to """{"action":"edit_queued","id":"t","request":"q","prompt":"new","editing":false}""",
                Action.StopAll to """{"action":"stop_all","include_acting":true}""",
                Action.ResumeAll to """{"action":"resume_all"}""",
                Action.KillThreadAndTools("t") to """{"action":"kill_thread_and_tools","id":"t"}""",
                Action.DismissNeed("t", "n", "v") to """{"action":"dismiss_need","id":"t","need":"n","version":"v"}""",
                Action.RestoreNeed("t", "n", "v") to """{"action":"restore_need","id":"t","need":"n","version":"v"}""",
                Action.CompleteNeed("t", "n", "v") to """{"action":"complete_need","id":"t","need":"n","version":"v"}""",
                Action.DismissAlert("t", "s1") to """{"action":"dismiss_alert","id":"t","item":"s1"}""",
                Action.DismissError("t", "e1") to """{"action":"dismiss_error","id":"t","item":"e1"}""",
                Action.SetPlacement("t", Placement.Backlog) to """{"action":"set_placement","id":"t","placement":"backlog"}""",
                Action.SetPlacement("t", Placement.Retired) to """{"action":"set_placement","id":"t","placement":"retired"}""",
                Action.SetPlacement("t", Placement.Active) to """{"action":"set_placement","id":"t","placement":"active"}""",
            )
        for ((action, wire) in written) assertEquals(parse(wire), action.json, "$action")
    }

    @Test
    fun aSendSteersWithItsAttachmentsAndShowsThemWhilePending() =
        runTest {
            val harness = connected()
            val picture = Attachment("/data/attachments/ab12.png", "plan.png", "image/png")
            harness.store.send(Fixtures.MAC, Fixtures.SHIP, "look", request = "send-1", delivery = Delivery.Steer, attachments = listOf(picture))
            assertEquals(listOf(picture), harness.store.pending.value[ship]?.single()?.item?.attachments, "the bubble shows the files at once")
            runCurrent()
            val sent = (harness.socket.calls("command") + harness.socket.calls("act")).single().args().getValue("action")
            assertEquals(Action.Send(Fixtures.SHIP, "send-1", "look", Delivery.Steer, listOf(picture)).json, sent)
        }

    @Test
    fun sendJoinsARunningTurnButWaitsBehindAQuestion() {
        assertEquals(Delivery.Steer, thread("t", status = ThreadStatus.Running).sendDelivery)
        assertEquals(Delivery.Steer, thread("t", status = ThreadStatus.Idle).sendDelivery, "on an idle thread a steer starts a turn")
        assertEquals(Delivery.Queue, thread("t", status = ThreadStatus.Waiting).sendDelivery, "a steer would skip the question")
    }

    @Test
    fun onlyAThreadCutOffMidTurnOffersResume() {
        assertTrue(thread("t", status = ThreadStatus.Disconnected).canResume)
        assertFalse(thread("t", status = ThreadStatus.Failed).canResume)
        assertFalse(thread("t", status = ThreadStatus.Disconnected, placement = Placement.Retired).canResume)
        assertFalse(thread("t", status = ThreadStatus.Disconnected).copy(setup = ThreadSetup("running", "git worktree add")).canResume)
    }

    private fun Harness.edits(): List<JsonElement> =
        socket.calls("act").map { it.args().getValue("action") }.filter { it.jsonObject.getValue("action").jsonPrimitive.content == "edit_queued" }

    private fun edit(editing: Boolean, prompt: String? = null): JsonElement =
        Action.EditQueued(Fixtures.SHIP, "send-3", prompt, editing).json

    @Test
    fun anEditHoldsTheQueuedMessageThenSavesItInOrder() =
        runTest {
            val harness = connected()
            val store = harness.store
            val message = QueuedMessage("send-3", Fixtures.SHIP, "later", "queued")
            assertTrue(store.holdQueued(Fixtures.MAC, message))
            // Saved before the host answered the call that opened the editor: it follows that call.
            val saved = async { store.saveQueued(Fixtures.MAC, message, "sooner") }
            runCurrent()
            assertTrue(saved.await())
            assertEquals(listOf(edit(editing = true), edit(editing = false, prompt = "sooner")), harness.edits())
            assertEquals(emptyMap(), store.queuedChanges.value)
            // Nothing is owed after a save: a later snapshot sends no release.
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, harness.edits().size)
        }

    @Test
    fun cancellingAnEditReleasesTheMessageUnchanged() =
        runTest {
            val harness = connected()
            val store = harness.store
            // One the desktop left in its editor is held already: opening it here asks for nothing.
            val message = QueuedMessage("send-3", Fixtures.SHIP, "later", "editing")
            assertTrue(message.isEditing)
            assertTrue(store.holdQueued(Fixtures.MAC, message))
            store.releaseQueued(Fixtures.MAC, message)
            runCurrent()
            assertEquals(listOf(edit(editing = false)), harness.edits())
            store.changeQueued(Fixtures.MAC, message, QueuedChange.Sending)
            assertFalse(store.holdQueued(Fixtures.MAC, message), "a message on its way is not edited")
        }

    @Test
    fun aReleaseTheHostNeverConfirmedIsPaidAfterItsNextSnapshot() =
        runTest {
            // The computer's queue holds the message in `editing`, as it does once the phone opened it.
            val held = Fixtures.snapshotJson().let { snapshot ->
                val queued = snapshot.getValue("queued").jsonArray.map { JsonObject(it.jsonObject + ("state" to JsonPrimitive("editing"))) }
                JsonObject(snapshot + ("queued" to JsonArray(queued)))
            }
            var refuse = false
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, held)
                        "needs" -> FakeHost.result(frame, needs())
                        "act" -> if (refuse) FakeHost.error(frame, "host unreachable") else FakeHost.result(frame, JsonObject(emptyMap()))
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            val message = checkNotNull(harness.mac().snapshot?.queued?.single())
            val queued = message.copy(state = "queued")
            fun releases() = harness.edits().count { it == Action.EditQueued(message.threadId, message.id, null, editing = false).json }

            store.holdQueued(Fixtures.MAC, queued)
            runCurrent()
            // The editor closes while the computer is out of reach: the release fails and is still owed.
            refuse = true
            store.releaseQueued(Fixtures.MAC, queued)
            runCurrent()
            assertEquals(1, releases())
            assertTrue(store.error.value?.contains("host unreachable") == true)

            refuse = false
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, releases(), "the next snapshot pays it")
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, releases(), "and it is paid once")
        }

    @Test
    fun aSaveConfirmedLateDoesNotForgetTheHoldOfAnEditorOpenedSince() =
        runTest {
            var unanswered: JsonObject? = null
            val harness =
                Harness(this, responder = { frame ->
                    val action = frame["args"]?.jsonObject?.get("action")?.jsonObject
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                        "needs" -> FakeHost.result(frame, needs())
                        // The first save's answer is slow to come.
                        "act" -> if (action?.get("prompt") != null && unanswered == null) null.also { unanswered = frame } else FakeHost.result(frame, JsonObject(emptyMap()))
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            val message = QueuedMessage("send-3", Fixtures.SHIP, "later", "queued")
            store.holdQueued(Fixtures.MAC, message)
            val saving = async { store.saveQueued(Fixtures.MAC, message, "sooner") }
            runCurrent()
            // The user leaves the thread and comes back before the computer answers.
            store.releaseQueued(Fixtures.MAC, message)
            assertTrue(store.holdQueued(Fixtures.MAC, message))
            runCurrent()
            assertEquals(listOf(edit(editing = true), edit(editing = false, prompt = "sooner")), harness.edits(), "the rest follow the save")

            harness.socket.deliver(FakeHost.result(checkNotNull(unanswered), JsonObject(emptyMap())))
            runCurrent()
            assertTrue(saving.await())
            // The editor open now still owes its release, and closing it pays.
            store.releaseQueued(Fixtures.MAC, message)
            runCurrent()
            assertEquals(
                listOf(edit(editing = true), edit(editing = false, prompt = "sooner"), edit(editing = false), edit(editing = true), edit(editing = false)),
                harness.edits(),
            )
        }

    @Test
    fun aSaveTheHostRefusedKeepsTheHoldAndSaysSo() =
        runTest {
            var refuse = true
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                        "needs" -> FakeHost.result(frame, needs())
                        "act" -> if (refuse) FakeHost.error(frame, "no longer queued") else FakeHost.result(frame, JsonObject(emptyMap()))
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            val message = QueuedMessage("send-3", Fixtures.SHIP, "later", "editing")
            store.holdQueued(Fixtures.MAC, message)
            val first = async { store.saveQueued(Fixtures.MAC, message, "sooner") }
            runCurrent()
            assertFalse(first.await(), "the editor keeps its text and offers the save again")
            refuse = false
            val second = async { store.saveQueued(Fixtures.MAC, message, "sooner") }
            runCurrent()
            assertTrue(second.await())
        }

    @Test
    fun theModelListSaysWhatAThreadRunsWithAndWhatEachModelTakes() =
        runTest {
            val catalog =
                parse(
                    """{"models":[
                        {"id":"claude-opus-5","api":"messages","owner":"anthropic","efforts":["low","medium","high","xhigh"],"contextWindows":[200000,1000000]},
                        {"id":"glm-5.3","api":"responses","owner":"zhipu","efforts":["low","high","max"],"contextWindows":[262144]},
                        {"id":"gpt-6-astra","api":"responses","owner":"openai","efforts":["low","medium","high","xhigh"],"contextWindows":[400000,1000000]}
                    ],"errors":[],"defaultModel":"gpt-6-astra","defaultEffort":"medium"}""",
                )
            val harness = connected { call, _ -> catalog.takeIf { call == "models" } ?: needs().takeIf { call == "needs" } }
            val list = harness.store.models(Fixtures.MAC)
            val unset = thread("t")
            assertEquals(ModelSettings("gpt-6-astra", "medium", null), list.settings(unset), "a thread with nothing chosen runs the host's defaults")
            val tuned = unset.copy(model = "claude-opus-5", effort = "xhigh", contextWindow = 1_000_000)
            assertEquals(ModelSettings("claude-opus-5", "xhigh", 1_000_000), list.settings(tuned))
            assertEquals(1_000_000, unset.copy(window = 1_000_000).chosenWindow, "a window from before contextWindow still counts")

            // Moving to a model keeps what it takes and drops what it does not.
            assertEquals("high", list.effort("glm-5.3", "xhigh"))
            assertEquals("max", list.effort("glm-5.3", "max"))
            assertNull(list.window("glm-5.3", 1_000_000))
            assertEquals(1_000_000, list.window("gpt-6-astra", 1_000_000))

            assertEquals(listOf("claude-opus-5", "gpt-6-astra", "glm-5.3"), list.listed("claude-opus-5").map { it.id }, "the thread's model, then by provider")
            assertEquals(listOf("custom-model", "gpt-6-astra", "claude-opus-5", "glm-5.3"), list.listed("custom-model").map { it.id })
            assertEquals(listOf("gpt-6-astra"), list.listed("claude-opus-5", "ASTRA").map { it.id })
            assertEquals(listOf("200K", "262K", "1M", "1.5M"), listOf(200_000L, 262_144L, 1_000_000L, 1_500_000L).map(ModelList::windowLabel))
        }

    @Test
    fun aHostFromBeforeTheseFeaturesIsNotAskedForThem() =
        runTest {
            val old = Fixtures.snapshotJson().let { JsonObject(it + ("capabilities" to JsonObject(it.getValue("capabilities").jsonObject - "modelSettings" - "needs" - "attachments" - "steers"))) }
            val harness =
                Harness(this, responder = { frame ->
                    if (frame.getValue("call").jsonPrimitive.content == "snapshot") FakeHost.result(frame, old) else FakeHost.responder()(frame)
                })
            harness.connect(this)
            assertFailsWith<IllegalStateException> { harness.store.models(Fixtures.MAC) }
            assertFailsWith<IllegalStateException> { harness.store.saveAttachment(Fixtures.MAC, "a.txt", "text/plain", byteArrayOf(1)) }
            assertEquals(emptyList(), harness.socket.calls("needs") + harness.socket.calls("models") + harness.socket.calls("save_attachment"))
            assertNull(harness.store.error.value)
            // It would lift a Stop's pause for a steer that crossed the Stop on its way, so it is sent none.
            harness.store.send(Fixtures.MAC, Fixtures.SHIP, "look", request = "send-1", delivery = Delivery.Steer)
            runCurrent()
            val sent = (harness.socket.calls("command") + harness.socket.calls("act")).single().args().getValue("action")
            assertEquals(Action.Send(Fixtures.SHIP, "send-1", "look", Delivery.Queue).json, sent)
        }

    @Test
    fun anEmptyNeedsListIsCurrentOnlyAfterTheLatestReadOnThisConnectionSucceeds() =
        runTest {
            val gate = ArrayList<JsonObject>()
            var hold = false
            val harness = Harness(this, responder = { frame ->
                when (frame.getValue("call").jsonPrimitive.content) {
                    "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                    "needs" -> if (hold && frame.getValue("host").jsonPrimitive.content == Fixtures.MAC) null.also { gate += frame }
                        else FakeHost.result(frame, needs())
                    else -> FakeHost.responder()(frame)
                }
            })
            harness.connect(this)
            val store = harness.store
            assertTrue(Fixtures.MAC in store.needsCurrent.value)
            hold = true
            val changed = FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-needs-changed")
            harness.socket.deliver(changed)
            runCurrent()
            val previous = gate.single()
            assertFalse(Fixtures.MAC in store.needsCurrent.value)
            store.resync(Fixtures.MAC)
            runCurrent()
            harness.socket.deliver(FakeHost.result(previous, needs()))
            runCurrent()
            val fresh = gate.last()
            assertNotEquals(previous, fresh)
            assertFalse(Fixtures.MAC in store.needsCurrent.value)
            harness.socket.deliver(FakeHost.error(fresh, "temporary read failure"))
            runCurrent()
            assertTrue(store.needs.value.getValue(Fixtures.MAC).needs.isEmpty())
            assertFalse(Fixtures.MAC in store.needsCurrent.value)
            hold = false
            harness.socket.deliver(changed)
            runCurrent()
            assertTrue(Fixtures.MAC in store.needsCurrent.value)
            store.apply(RelayUpdate.Hosts(emptyList()))
            assertFalse(Fixtures.MAC in store.needsCurrent.value)
        }

    @Test
    fun forgottenNeedsReadCannotFinishOrRestartItsReplacementsRefresh() =
        runTest {
            val held = ArrayList<JsonObject>()
            val harness = Harness(this, responder = { frame ->
                when (frame.getValue("call").jsonPrimitive.content) {
                    "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                    "needs" -> if (frame.getValue("host").jsonPrimitive.content == Fixtures.MAC) null.also { held += frame }
                        else FakeHost.result(frame, needs())
                    else -> FakeHost.responder()(frame)
                }
            })
            harness.connect(this)
            val store = harness.store
            val old = held.single()
            store.forgetHosts(setOf(Fixtures.MAC))
            store.apply(RelayUpdate.Hosts(Fixtures.hosts()))
            runCurrent()
            assertEquals(2, held.size)
            val replacement = held.last()
            harness.socket.deliver(FakeHost.result(old, needs()))
            runCurrent()
            assertTrue(Fixtures.MAC in store.needsLoading.value)
            assertFalse(Fixtures.MAC in store.needsCurrent.value)
            harness.socket.deliver(FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-needs-changed"))
            runCurrent()
            assertEquals(2, held.size)
            harness.socket.deliver(FakeHost.result(replacement, needs()))
            runCurrent()
            assertEquals(3, held.size)
            harness.socket.deliver(FakeHost.result(held.last(), needs()))
            runCurrent()
            assertTrue(Fixtures.MAC in store.needsCurrent.value)
            assertFalse(Fixtures.MAC in store.needsLoading.value)
        }

    @Test
    fun aMacRolledBackToABuildWithoutTheListShowsNoneOfItsOldOne() =
        runTest {
            val capable = Fixtures.snapshotJson()
            val older = JsonObject(capable + ("capabilities" to JsonObject(capable.getValue("capabilities").jsonObject - "needs")))
            val waiting = Need(id = "action", kind = "decision", title = "Rotate the staging key", threadId = Fixtures.SHIP, threadTitle = "Ship", since = "2026-10-19T17:00:00.000Z", version = "v1")
            var snapshot = capable
            var holding = false
            var held: JsonObject? = null
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "needs" -> if (holding) null.also { held = frame } else FakeHost.result(frame, needs(waiting))
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            assertEquals(listOf(waiting), store.needs.value[Fixtures.MAC]?.needs)

            // A read of the list is on its way when the computer comes back as the older build.
            holding = true
            harness.socket.deliver(FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-needs-changed"))
            runCurrent()
            snapshot = older
            store.resync(Fixtures.MAC)
            runCurrent()
            // That build reports no change to the list, so a card kept from before could never be cleared.
            assertNull(store.needs.value[Fixtures.MAC])
            harness.socket.deliver(FakeHost.result(checkNotNull(held), needs(waiting)))
            runCurrent()
            assertNull(store.needs.value[Fixtures.MAC], "the answer to the earlier read does not bring it back")
            assertNull(store.error.value)
        }

    @Test
    fun retryingASteerOnAMacThatNoLongerTakesOneWaitsForTheTurn() =
        runTest {
            val capable = Fixtures.snapshotJson()
            // The same computer after a rollback to a build from before steering and kept sends.
            val older = JsonObject(capable + ("capabilities" to JsonObject(capable.getValue("capabilities").jsonObject - "steers" - "commands")))
            var snapshot = capable
            var answering = false
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "needs" -> FakeHost.result(frame, needs())
                        "act" -> if (answering) FakeHost.result(frame, JsonObject(emptyMap())) else FakeHost.error(frame, "host unreachable")
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            store.send(Fixtures.MAC, Fixtures.SHIP, "look", request = "send-1", delivery = Delivery.Steer)
            runCurrent()
            assertTrue(store.pending.value[ship]?.single()?.error != null, "the steer was not confirmed")

            snapshot = older
            answering = true
            store.apply(RelayUpdate.Hosts(emptyList()))
            harness.socket.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertNull(harness.mac().snapshot?.capabilities?.steers)
            store.retryPending(ship, "send-1")
            runCurrent()
            val deliveries =
                harness.socket.calls("act").map { it.args().getValue("action").jsonObject }
                    .filter { it.getValue("action").jsonPrimitive.content == "send" }
                    .map { it.getValue("delivery").jsonPrimitive.content }
            // On that build a steer could skip an open question or lift a Stop's pause.
            assertEquals(listOf("steer", "queue"), deliveries)
        }

    private fun TestScope.holdingUploads(): Harness =
        Harness(this, responder = { frame ->
            when (frame.getValue("call").jsonPrimitive.content) {
                "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                "needs" -> FakeHost.result(frame, needs())
                "save_attachment" -> null
                else -> FakeHost.responder()(frame)
            }
        }).also { it.connect(this) }

    @Test
    fun filesGoToTheMacOneAtATime() =
        runTest {
            val harness = holdingUploads()
            fun uploads() = harness.socket.calls("save_attachment")
            val names = listOf("one.txt", "two.txt", "three.txt")
            val saved = names.map { name -> async { harness.store.saveAttachment(Fixtures.MAC, name, "text/plain", name.toByteArray()) } }
            runCurrent()
            // Together they could be more than the socket queues to send, which closes it.
            assertEquals(listOf("one.txt"), uploads().map { it.args().getValue("name").jsonPrimitive.content })
            for (name in names) {
                val frame = uploads().last()
                assertEquals(name, frame.args().getValue("name").jsonPrimitive.content, "in the order picked")
                harness.socket.deliver(FakeHost.result(frame, Attachment("/data/attachments/$name", name, "text/plain").toJson()))
                runCurrent()
            }
            assertEquals(names, saved.map { it.await().name })
            assertEquals(3, uploads().size)
        }

    @Test
    fun aFileWhoseCallerLeftStillHoldsTheNextOneBack() =
        runTest {
            val harness = holdingUploads()
            fun uploads() = harness.socket.calls("save_attachment")
            fun names() = uploads().map { it.args().getValue("name").jsonPrimitive.content }
            val first = async { harness.store.saveAttachment(Fixtures.MAC, "one.txt", "text/plain", "one".toByteArray()) }
            runCurrent()
            // The screen that asked closes. The socket still holds the file's bytes.
            first.cancel()
            runCurrent()
            val second = async { harness.store.saveAttachment(Fixtures.MAC, "two.txt", "text/plain", "two".toByteArray()) }
            runCurrent()
            assertEquals(listOf("one.txt"), names(), "the next file waits for the one on the wire")
            harness.socket.deliver(FakeHost.result(uploads().single(), Attachment("/data/attachments/one.txt", "one.txt", "text/plain").toJson()))
            runCurrent()
            assertEquals(listOf("one.txt", "two.txt"), names())
            harness.socket.deliver(FakeHost.result(uploads().last(), Attachment("/data/attachments/two.txt", "two.txt", "text/plain").toJson()))
            runCurrent()
            assertEquals("two.txt", second.await().name)
        }

    @Test
    fun missingAttachmentReplyRetiresItsSocketAndOnlyTheQueuedFileGoesOnTheReplacement() =
        runTest {
            val harness = holdingUploads()
            val second = ScriptedSocket()
            second.responder = host { call, args ->
                if (call == "save_attachment") {
                    val name = args.getValue("name").jsonPrimitive.content
                    Attachment("/data/attachments/$name", name, "text/plain").toJson()
                } else needs()
            }
            harness.opener.enqueue(second)
            fun names(socket: ScriptedSocket) = socket.calls("save_attachment").map { it.args().getValue("name").jsonPrimitive.content }

            val one = async { runCatching { harness.store.saveAttachment(Fixtures.MAC, "one.txt", "text/plain", "one".toByteArray()) } }
            val two = async { harness.store.saveAttachment(Fixtures.MAC, "two.txt", "text/plain", "two".toByteArray()) }
            runCurrent()
            assertEquals(listOf("one.txt"), names(harness.socket))

            advanceTimeBy(RelayClient.ATTACHMENT_TIMEOUT_MS)
            assertTrue(harness.socket.pings > 0 && one.isActive && two.isActive)
            runCurrent()
            assertTrue(one.await().exceptionOrNull() is StoreError.TimedOut)
            assertTrue(harness.socket.closed)
            assertEquals(listOf("one.txt"), names(harness.socket))
            assertTrue(two.isActive && names(second).isEmpty(), "wait for the new snapshot")
            second.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(listOf("two.txt"), names(second))
            assertEquals("two.txt", two.await().name)

            val retry = harness.store.saveAttachment(Fixtures.MAC, "one.txt", "text/plain", "one".toByteArray())
            assertEquals("one.txt", retry.name)
            assertEquals(listOf("two.txt", "one.txt"), names(second), "only an explicit retry resends the first file")
        }

    @Test
    fun disconnectFailsTheAdmittedFileAndCancellingDuringReconnectWithdrawsAQueuedFile() =
        runTest {
            val harness = holdingUploads()
            val next = ScriptedSocket().apply { responder = harness.socket.responder }
            harness.opener.enqueue(next)
            fun save(name: String) = async { runCatching { harness.store.saveAttachment(Fixtures.MAC, name, "text/plain", name.toByteArray()) } }
            val lost = save("lost")
            val removed = save("removed")
            val kept = save("kept")
            runCurrent()
            harness.socket.drop()
            runCurrent()
            assertTrue(lost.await().exceptionOrNull() is RelayError.ConnectionLost)
            removed.cancel()
            advanceTimeBy(RelayTiming().firstBackoff + 1)
            assertTrue(next.calls("save_attachment").isEmpty())
            next.deliver(FakeHost.hostsFrame)
            runCurrent()
            val frame = next.calls("save_attachment").single()
            assertEquals("kept", frame.args().getValue("name").jsonPrimitive.content)
            // Cross the old call's deadline while the replacement still has a pending upload.
            advanceTimeBy(RelayClient.ATTACHMENT_TIMEOUT_MS - RelayTiming().firstBackoff)
            assertFalse(next.closed)
            next.deliver(FakeHost.result(frame, Attachment("/data/kept", "kept", "text/plain").toJson()))
            assertEquals("kept", kept.await().getOrThrow().name)
            assertEquals(1, next.calls("save_attachment").size)
        }

    @Test
    fun queuedCancellationWithdrawsOnlyThatFileAndEachAdmissionGetsItsOwnDeadline() =
        runTest {
            val harness = holdingUploads()
            fun save(name: String) = async { harness.store.saveAttachment(Fixtures.MAC, name, "text/plain", name.toByteArray()) }
            val first = save("first")
            val removed = save("removed")
            val last = save("last")
            runCurrent()
            removed.cancel()
            for ((name, upload) in listOf("first" to first, "last" to last)) {
                advanceTimeBy(RelayClient.ATTACHMENT_TIMEOUT_MS - 1)
                assertTrue(upload.isActive)
                val frame = harness.socket.calls("save_attachment").last()
                assertEquals(name, frame.args().getValue("name").jsonPrimitive.content)
                harness.socket.deliver(FakeHost.result(frame, Attachment("/data/$name", name, "text/plain").toJson()))
                runCurrent()
                assertEquals(name, upload.await().name)
            }
            advanceTimeBy(RelayClient.ATTACHMENT_TIMEOUT_MS)
            assertFalse(harness.socket.closed, "a late timer cannot retire a healthy socket")
            assertEquals(2, harness.socket.calls("save_attachment").size)
        }

    @Test
    fun aFilePickedWhileTheMacReloadsWaitsForItInsteadOfBeingRefused() =
        runTest {
            var held: JsonObject? = null
            var holding = false
            val saved = Attachment("/data/attachments/9f.txt", "notes.txt", "text/plain")
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> if (holding) null.also { held = frame } else FakeHost.result(frame, Fixtures.snapshotJson())
                        "needs" -> FakeHost.result(frame, needs())
                        "save_attachment" -> FakeHost.result(frame, saved.toJson())
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            // Coming back from the system's file picker reloads the computer, and the file is read before that ends.
            holding = true
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            val result = async { harness.store.saveAttachment(Fixtures.MAC, "notes.txt", "text/plain", "from the phone".toByteArray()) }
            runCurrent()
            assertTrue(result.isActive && harness.socket.calls("save_attachment").isEmpty(), "it waits for the computer")
            harness.socket.deliver(FakeHost.result(checkNotNull(held), Fixtures.snapshotJson()))
            runCurrent()
            assertEquals(saved, result.await())

            // A computer that does not come back in time refuses it, with the reason.
            holding = true
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            val late = async { runCatching { harness.store.saveAttachment(Fixtures.MAC, "notes.txt", "text/plain", "again".toByteArray()) } }
            advanceTimeBy(ThreadStore.READY_WAIT + 1)
            runCurrent()
            assertTrue(late.await().exceptionOrNull() is StoreError.HostNotReady)
            assertEquals(1, harness.socket.calls("save_attachment").size)
        }

    @Test
    fun aThreadKnownOnlyByItsRetiredTitleHasNoSettingsToChange() =
        runTest {
            val retired = "00000000-0000-4000-8000-00000000dead"
            val snapshot = Fixtures.snapshotJson().let { JsonObject(it + ("retiredTitles" to buildJsonObject { put(retired, "Shipped last week") })) }
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "needs" -> FakeHost.result(frame, needs())
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val mac = harness.mac()
            // Its row is made up here, with no model: the picker would send that back as the thread's choice.
            assertEquals("", mac.thread(retired)?.model)
            assertFalse(mac.hasRow(retired))
            assertTrue(mac.hasRow(Fixtures.SHIP))
        }

    @Test
    fun anAttachmentTravelsInOneCallAndALargeOneIsRefusedHere() =
        runTest {
            val saved = Attachment("/data/attachments/9f.txt", "notes.txt", "text/plain")
            val harness = connected { call, _ -> saved.toJson().takeIf { call == "save_attachment" } ?: needs().takeIf { call == "needs" } }
            val result = async { harness.store.saveAttachment(Fixtures.MAC, "notes.txt", "text/plain", "from the phone".toByteArray()) }
            runCurrent()
            assertEquals(saved, result.await())
            assertEquals(
                parse("""{"name":"notes.txt","mediaType":"text/plain","bytesBase64":"ZnJvbSB0aGUgcGhvbmU="}"""),
                harness.socket.calls("save_attachment").single().args(),
            )
            assertFailsWith<StoreError.AttachmentTooLarge> {
                harness.store.saveAttachment(Fixtures.MAC, "film.mov", "video/quicktime", ByteArray(ThreadStore.ATTACHMENT_LIMIT + 1))
            }
            assertEquals(1, harness.socket.calls("save_attachment").size, "a file too large for the socket is not sent")
        }

    @Test
    fun aPictureIsReadFromTheHostsDataUrl() =
        runTest {
            val document = parse("""{"path":"/repo/out/chart.png","url":"data:image/png;base64,iVBORw=="}""")
            val harness = connected { call, _ -> document.takeIf { call == "read_image" } ?: needs().takeIf { call == "needs" } }
            val image = async { harness.store.readImage(Fixtures.MAC, "out/chart.png", "/repo") }
            runCurrent()
            assertEquals("image/png", image.await().mediaType)
            assertContentEquals(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47), image.await().bytes)
            assertEquals(parse("""{"path":"out/chart.png","cwd":"/repo"}"""), harness.socket.calls("read_image").single().args())
            assertFailsWith<IllegalArgumentException> { ImageDocument("/x", "https://example.com/x.png").image() }
        }

    @Test
    fun stopAllAndResumeReportWhatTheHostDid() =
        runTest {
            val harness =
                connected { call, args ->
                    when (args["action"]?.jsonObject?.get("action")?.jsonPrimitive?.content.takeIf { call == "act" }) {
                        "stop_all" -> parse("""{"stopped":2,"paused":1,"failures":["vm-office: timed out"]}""")
                        "resume_all" -> parse("""{"resumed":1,"failures":[]}""")
                        else -> needs().takeIf { call == "needs" }
                    }
                }
            val stopped = async { harness.store.stopAll(Fixtures.MAC) }
            val resumed = async { harness.store.resumeAll(Fixtures.MAC) }
            runCurrent()
            assertEquals(StoppedAll(stopped = 2, paused = 1, failures = listOf("vm-office: timed out")), stopped.await())
            assertEquals("Stopped 3 threads. Resume stopped threads brings them back. 1 computer error: vm-office: timed out.", StopAllReport.stopped(stopped.await()))
            assertEquals("Resumed 1 thread.", StopAllReport.resumed(resumed.await()))
            assertEquals("Nothing was stopped by Stop all.", StopAllReport.resumed(ResumedAll()))
            assertEquals(
                "Every running turn on Mac and the hosts linked to it stops, and its persistent threads stop ticking. " +
                    "1 turn is running on Mac now. 2 queued messages stay queued. Resume stopped threads brings them back.",
                StopAllReport.confirmation("Mac", running = 1, queued = 2),
            )
        }

    @Test
    fun needsYouIsReadAfterTheSnapshotAndAgainWhenTheHostSaysItChanged() =
        runTest {
            var listed = needs(need("d1"))
            val gate = ArrayList<JsonObject>()
            var hold = false
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                        "needs" -> if (hold) null.also { gate.add(frame) } else FakeHost.result(frame, listed)
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)
            val store = harness.store
            assertEquals(listOf("d1"), store.needs.value[Fixtures.MAC]?.needs?.map { it.id })

            val changed = FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-needs-changed")
            listed = needs(need("d1"), need("d2"))
            harness.socket.deliver(changed)
            runCurrent()
            assertEquals(listOf("d1", "d2"), store.needs.value[Fixtures.MAC]?.needs?.map { it.id })

            // Changes that arrive while a read is on its way cost one more read, and none is lost.
            hold = true
            harness.socket.deliver(changed)
            runCurrent()
            harness.socket.deliver(changed)
            harness.socket.deliver(changed)
            runCurrent()
            assertEquals(1, gate.size)
            hold = false
            listed = needs(need("d2"))
            harness.socket.deliver(FakeHost.result(gate.single(), needs(need("d1"), need("d2"))))
            runCurrent()
            assertEquals(listOf("d2"), store.needs.value[Fixtures.MAC]?.needs?.map { it.id }, "the list read last is the one shown")
            assertEquals(4, harness.socket.calls("needs").filter { it.getValue("host").jsonPrimitive.content == Fixtures.MAC }.size)
        }

    @Test
    fun theInboxKeepsAQuestionAsItsRowAndEverythingElseAsACard() {
        val host = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = Fixtures.snapshot())
        val questions = QuestionInbox.rows(listOf(host))
        assertEquals(listOf("q1", "ap1"), questions.map { it.item.id })
        val list =
            NeedsList(
                listOf(
                    need("item:q", kind = "question", question = null),
                    need("decision-q1", question = "q1"),
                    need("pr", kind = "pr_approval", since = "2026-10-19T18:00:00.000Z", declared = "pr_approval"),
                    need("action", kind = "decision", since = "2026-10-19T16:00:00.000Z", declared = "action"),
                    need("gone", dismissed = true),
                    need("legacy", dismissed = true).copy(legacy = true),
                ),
            )
        val inbox = NeedsInbox.of(listOf(host), mapOf(Fixtures.MAC to list))
        assertEquals(listOf("ap1", "q1"), inbox.requests.mapNotNull { it.item?.id }, "the approval blocks a tool and comes before the question")
        assertEquals("decision-q1", inbox.requests.single { it.item == questions.first().item }.need?.id, "a decision gives its question's row its context")
        assertEquals(listOf("action", "pr"), inbox.requests.filter { it.item == null }.map { it.need?.id }, "the rest are cards, oldest first")
        assertEquals(listOf("gone"), inbox.dismissed.map { it.need.id })

        // A dismissed decision leaves the list with its question, until it is restored.
        val dismissed = NeedsList(listOf(need("decision-q1", question = "q1", dismissed = true)))
        val after = NeedsInbox.of(listOf(host), mapOf(Fixtures.MAC to dismissed))
        assertEquals(listOf("ap1"), after.requests.map { it.item?.id })
        assertEquals(listOf("decision-q1"), after.dismissed.map { it.need.id })
        assertEquals(Action.RestoreNeed(Fixtures.REVIEW, "decision-q1", "v-decision-q1"), after.dismissed.single().need.dismissal(false))
        assertTrue(NeedsInbox.of(emptyList(), emptyMap()).isEmpty)
    }

    @Test
    fun dismissingADecisionKeepsAnotherThreadsRequestWithTheSameId() {
        val snapshot = Fixtures.snapshot()
        val question = snapshot.items.single { it.id == "q1" }
        val other = question.copy(threadId = Fixtures.SHIP)
        val host = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = snapshot.copy(items = listOf(other, question)))
        val decision = need("decision", thread = question.threadId, question = question.id, dismissed = true)
        val inbox = NeedsInbox.of(listOf(host), mapOf(Fixtures.MAC to NeedsList(listOf(decision))))
        assertEquals(other, inbox.requests.single().item)
        assertEquals(decision, inbox.dismissed.single().need)
    }

    @Test
    fun aNeedSaysWhatItIsAndWhatMayBeDoneWithIt() {
        val action = need("a", declared = "action")
        assertEquals("Action", action.label)
        assertTrue(action.canComplete)
        assertFalse(action.copy(memory = true).canComplete, "a memory proposal settles on the desktop")
        assertFalse(need("d").canComplete, "a decision is answered, not marked done")
        val pr = need("p", kind = "pr_failed", declared = null).copy(pr = NeedPR(url = "https://github.com/o/r/pull/7"))
        assertEquals("PR" to "https://github.com/o/r/pull/7", pr.label to pr.link)
        assertNull(need("d").copy(url = "thread:abc").link, "a thread link opens the thread, not a browser")
        // A need written by a newer host still decodes and shows.
        val unknown = parse("""{"id":"x","kind":"review_wave","title":"New","threadId":"t","extra":{"a":1}}""").decode<Need>()
        assertEquals("Decision", unknown.label)
    }

    @Test
    fun picturesInAReplyAreKeptApartFromItsText() {
        val blocks = MarkdownParser.blocks("Here it is: ![the chart](out/chart.png) and ![](https://example.com/a.png)")
        val inline = (blocks.single() as MarkdownBlock.Paragraph).inline
        val pictures = MarkdownParser.pictures(inline)
        assertEquals(listOf("out/chart.png" to "the chart", "https://example.com/a.png" to ""), pictures.map { it.destination to it.description })
        assertEquals(listOf(false, true), pictures.map { it.isRemote }, "one on the host is read from it; one on the web is a link")
        assertEquals("Here it is: the chart and https://example.com/a.png", MarkdownParser.plain(inline), "where it is not drawn it reads as before")
        val linked = (MarkdownParser.blocks("[![badge](b.png)](https://example.com)").single() as MarkdownBlock.Paragraph).inline
        assertEquals(listOf("b.png"), MarkdownParser.pictures(linked).map { it.destination })
    }

    @Test
    fun anAlertIsOpenUntilItIsResolved() {
        val snapshot = Fixtures.snapshot()
        assertEquals(listOf("s1"), snapshot.items.filter { it.isOpenAlert }.map { it.id })
        val resolved = RiverPilotJson.decodeFromJsonElement(RuntimeEvent.serializer(), buildJsonObject {
            put("kind", "item")
            put("threadId", Fixtures.JANITOR)
            put("item", snapshot.items.first { it.id == "s1" }.copy(state = ItemState.Resolved).toJson())
        })
        val after = SnapshotReducer.applyMetadata(snapshot, resolved)
        assertEquals(emptyList(), after.items.filter { it.isOpenAlert })
        assertNull(after.alerts[Fixtures.JANITOR], "the thread no longer needs the user for it")
        assertEquals(JsonPrimitive("dismiss_alert"), Action.DismissAlert(Fixtures.JANITOR, "s1").json["action"])
    }

    @Test
    fun warpMovesUseTheDestinationCapabilityOnOneConnection() = runTest {
        val snapshot = Fixtures.snapshotJson()
        val supported = snapshot.getValue("capabilities").jsonObject.getValue("rootWarpMoves")
        val move = Action.MoveWarp("A", Placement.Active, "B")
        val marked = JsonObject(move.json + ("anchor" to JsonPrimitive("root")))
        val hosts = listOf(Fixtures.MAC, Fixtures.MINI)
        val rename = Action.UpdateWarp("A", "Plans")
        for (capable in hosts) {
            // The Mac advertises its own sidebar and proxies the mini on the same socket.
            fun respond(frame: JsonObject): JsonElement? {
                if (frame.getValue("call") != JsonPrimitive("snapshot")) {
                    return FakeHost.responder()(frame)
                }
                val host = frame.getValue("host").jsonPrimitive.content
                val capabilities = buildJsonObject {
                    put("warpEdits", true)
                    put("sidebarOrder", host == Fixtures.MAC)
                    if (host == capable) put("rootWarpMoves", supported)
                    else if (host == Fixtures.MINI) put("rootWarpMoves", false)
                }
                return FakeHost.result(frame, JsonObject(snapshot + ("capabilities" to capabilities)))
            }
            val harness = Harness(this, responder = ::respond)
            harness.connect(this)
            for (host in hosts) {
                val allowed = host == capable
                assertEquals(allowed, harness.store.host(host)?.canMoveWarps)
                assertEquals(allowed, harness.store.act(host, move))
                assertTrue(harness.store.act(host, rename))
                val sent = harness.socket.calls("act").filter { it["host"] == JsonPrimitive(host) }
                assertEquals(if (allowed) listOf(marked, rename.json) else listOf(rename.json), sent.map { it.args()["action"] })
            }
        }
    }

    @Test
    fun setPlacementIsGatedOnPlacementEditsCapability() =
        runTest {
            val capable = Fixtures.snapshotJson()
            val older =
                JsonObject(
                    capable + ("capabilities" to JsonObject(capable.getValue("capabilities").jsonObject - "placementEdits")),
                )
            var snapshot = capable
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "needs" -> FakeHost.result(frame, needs())
                        else -> FakeHost.responder()(frame)
                    }
                })
            harness.connect(this)

            // Capable host accepts SetPlacement and sends the exact wire action.
            harness.store.performAction(Fixtures.MAC, Action.SetPlacement(Fixtures.SHIP, Placement.Backlog))
            runCurrent()
            val sent = harness.socket.calls("act").single().args().getValue("action")
            assertEquals(Action.SetPlacement(Fixtures.SHIP, Placement.Backlog).json, sent)

            // Older host without placementEdits is rejected locally without touching the socket.
            snapshot = older
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            assertNull(harness.mac().snapshot?.capabilities?.placementEdits)
            assertFailsWith<IllegalStateException> {
                harness.store.performAction(Fixtures.MAC, Action.SetPlacement(Fixtures.SHIP, Placement.Retired))
            }
            assertEquals(1, harness.socket.calls("act").size, "old daemon must not receive SetPlacement")
        }

    @Test
    fun threadPersistenceDecodesOnNewAndOldSnapshots() {
        val withPersistence =
            parse(
                """{"id":"t1","title":"Standing","cwd":"/repo","model":"m","placement":"active","position":0,"status":"idle","unread":false,"persistent":{"tickSecs":3600,"failures":0}}""",
            ).decode<RiverPilotThread>()
        assertTrue(withPersistence.isPersistent)
        assertEquals(3600L, withPersistence.persistent?.tickSecs)

        val withoutPersistence =
            parse(
                """{"id":"t2","title":"Plain","cwd":"/repo","model":"m","placement":"active","position":1,"status":"idle","unread":false}""",
            ).decode<RiverPilotThread>()
        assertFalse(withoutPersistence.isPersistent)
        assertNull(withoutPersistence.persistent)
    }

    @Test
    fun placementActionsAndConfirmationMirrorDesktopRules() {
        val activeIdle = thread("t-active", placement = Placement.Active, status = ThreadStatus.Idle)
        val activeRunning = thread("t-run", placement = Placement.Active, status = ThreadStatus.Running)
        val backlogIdle = thread("t-back", placement = Placement.Backlog, status = ThreadStatus.Idle)
        val retired = thread("t-ret", placement = Placement.Retired, status = ThreadStatus.Idle)
        val pinned = activeIdle.copy(id = "t-pin", delegate = true)
        val child = activeIdle.copy(id = "t-child", parent = activeIdle.id)

        assertEquals(emptyList(), placementActions(activeIdle, canEditPlacement = false))
        assertEquals(
            listOf(
                PlacementMenuAction(Placement.Backlog, enabled = true),
                PlacementMenuAction(Placement.Retired, enabled = true),
            ),
            placementActions(activeIdle, canEditPlacement = true),
        )
        assertEquals(
            listOf(
                PlacementMenuAction(Placement.Backlog, enabled = true),
                PlacementMenuAction(Placement.Retired, enabled = false),
            ),
            placementActions(activeRunning, canEditPlacement = true),
        )
        assertEquals(
            listOf(
                PlacementMenuAction(Placement.Active, enabled = true),
                PlacementMenuAction(Placement.Retired, enabled = true),
            ),
            placementActions(backlogIdle, canEditPlacement = true),
        )
        assertEquals(emptyList(), placementActions(retired, canEditPlacement = true))
        assertEquals(emptyList(), placementActions(retired.copy(parent = activeIdle.id), canEditPlacement = true))
        assertEquals(emptyList(), placementActions(pinned, canEditPlacement = true))
        assertEquals(
            listOf(PlacementMenuAction(Placement.Active, enabled = true)),
            placementActions(pinned.copy(placement = Placement.Backlog), canEditPlacement = true),
        )
        assertEquals(emptyList(), placementActions(child, canEditPlacement = true))

        fun currentHost(
            id: String,
            threads: List<RiverPilotThread>,
            sidebar: List<SidebarThread>? = null,
            placementEdits: Boolean? = true,
            online: Boolean = true,
            syncing: Boolean = false,
            syncGeneration: Int = 1,
        ) =
            HostState(
                id = id,
                name = id,
                online = online,
                lastSeen = 0L,
                syncing = syncing,
                syncGeneration = syncGeneration,
                snapshot =
                    Snapshot(
                        threads = threads,
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        capabilities = Capabilities(placementEdits = placementEdits),
                        sidebarThreads = sidebar,
                    ),
            )

        val standing = activeIdle.copy(id = "t-stand", title = "Monitor", persistent = ThreadPersistence(3600))
        val standingBacklog = standing.copy(placement = Placement.Backlog)
        val plainParent = activeIdle.copy(id = "t-parent", title = "Parent")
        val standingChild = activeIdle.copy(id = "t-sub", title = "Watcher", parent = plainParent.id, persistent = ThreadPersistence(1800))
        val retiredStandingChild = standingChild.copy(id = "t-sub-ret", title = "Old Watcher", placement = Placement.Retired)
        val grandchild = activeIdle.copy(id = "t-grand", title = "Deep", parent = standingChild.id, persistent = ThreadPersistence(900))
        val family = listOf(plainParent, standingChild, retiredStandingChild, grandchild)

        // Plain threads ask before either move, too.
        val backlog = placementConfirmation(activeIdle, Placement.Backlog, listOf(currentHost("mac", listOf(activeIdle))), "mac")
        assertEquals(Placement.Backlog, backlog?.target)
        assertEquals(activeIdle, backlog?.thread)
        val plainRetireConfirm =
            placementConfirmation(activeIdle, Placement.Retired, listOf(currentHost("mac", listOf(activeIdle))), "mac")
        assertEquals(Placement.Retired, plainRetireConfirm?.target)
        assertEquals(emptyList(), plainRetireConfirm?.subthreads)
        assertEquals(
            Placement.Retired,
            placementConfirmation(backlogIdle, Placement.Retired, listOf(currentHost("mac", listOf(backlogIdle))), "mac")?.target,
        )
        assertNull(placementConfirmation(backlogIdle, Placement.Active, listOf(currentHost("mac", listOf(backlogIdle))), "mac"))

        // Persistent thread confirms Backlog and Retire, never Active.
        val standingHosts = listOf(currentHost("mac", listOf(standing)))
        val backlogConfirm = placementConfirmation(standing, Placement.Backlog, standingHosts, "mac")
        assertEquals(Placement.Backlog, backlogConfirm?.target)
        assertEquals(emptyList(), backlogConfirm?.subthreads)
        val retireConfirm = placementConfirmation(standing, Placement.Retired, standingHosts, "mac")
        assertEquals(Placement.Retired, retireConfirm?.target)
        val standingBacklogHosts = listOf(currentHost("mac", listOf(standingBacklog)))
        assertEquals(Placement.Retired, placementConfirmation(standingBacklog, Placement.Retired, standingBacklogHosts, "mac")?.target)
        assertNull(placementConfirmation(standingBacklog, Placement.Active, standingBacklogHosts, "mac"))
        assertNull(placementConfirmation(standingBacklog, Placement.Backlog, standingBacklogHosts, "mac"))

        // Non-persistent parent with persistent non-retired descendants confirms and lists only live persistent ones;
        // already-retired descendants stay out of familyKeys so unreachable retired drafts cannot block parent Retire.
        val parentConfirm = placementConfirmation(plainParent, Placement.Retired, listOf(currentHost("mac", family)), "mac")
        assertEquals(listOf("Watcher", "Deep"), parentConfirm?.subthreads)
        assertEquals(emptyList(), parentConfirm?.unknownSubthreads)
        assertEquals(
            setOf(
                ThreadKey("mac", plainParent.id),
                ThreadKey("mac", standingChild.id),
                ThreadKey("mac", grandchild.id),
            ),
            parentConfirm?.familyKeys,
        )

        // Cycle safety in parent links through familyPersistence.
        val cycA = activeIdle.copy(id = "c-a", title = "Cycle A", parent = "c-b", persistent = ThreadPersistence(600))
        val cycB = activeIdle.copy(id = "c-b", title = "Cycle B", parent = "c-a", persistent = ThreadPersistence(600))
        val cycleFamily = familyPersistence("mac", "c-a", listOf(currentHost("mac", listOf(cycA, cycB))))
        assertEquals(listOf("Cycle B"), cycleFamily.persistentSubthreads)
        assertEquals(setOf(ThreadKey("mac", "c-a"), ThreadKey("mac", "c-b")), cycleFamily.familyKeys)
    }

    @Test
    fun crossComputerFamilyPersistenceCoversKnownOlderCachedDuplicateAndUnavailableDescendants() {
        val parent = thread("t-parent", title = "Coordinator", placement = Placement.Active, status = ThreadStatus.Idle)
        val vmPersistentChild =
            thread("t-vm-stand", title = "VM Monitor", placement = Placement.Active, status = ThreadStatus.Idle)
                .copy(parent = parent.id, persistent = ThreadPersistence(1800))
        val vmPlainChild =
            thread("t-vm-plain", title = "VM Plain", placement = Placement.Active, status = ThreadStatus.Idle)
                .copy(parent = parent.id)
        val vmUnknownStub =
            SidebarThread(
                id = "t-vm-offline",
                host = "vm-offline",
                title = "Offline Child",
                placement = Placement.Active,
                position = 0,
                parent = parent.id,
                status = ThreadStatus.Idle,
                unread = false,
            )

        fun hostState(
            id: String,
            threads: List<RiverPilotThread>,
            sidebar: List<SidebarThread>? = null,
            placementEdits: Boolean? = true,
            online: Boolean = true,
            syncing: Boolean = false,
            syncGeneration: Int = 1,
        ) =
            HostState(
                id = id,
                name = id,
                online = online,
                lastSeen = 0L,
                syncing = syncing,
                syncGeneration = syncGeneration,
                snapshot =
                    Snapshot(
                        threads = threads,
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        capabilities = Capabilities(placementEdits = placementEdits),
                        sidebarThreads = sidebar,
                    ),
            )

        // 1. Cross-computer persistent descendant on another current capable host triggers Backlog and Retire confirmation.
        val macHost = hostState("mac", listOf(parent))
        val vmHost = hostState("vm", listOf(vmPersistentChild))
        val crossBacklog = placementConfirmation(parent, Placement.Backlog, listOf(macHost, vmHost), "mac")
        assertEquals(listOf("VM Monitor"), crossBacklog?.subthreads)
        assertEquals(emptyList(), crossBacklog?.unknownSubthreads)
        assertEquals(
            setOf(ThreadKey("mac", parent.id), ThreadKey("vm", vmPersistentChild.id)),
            crossBacklog?.familyKeys,
        )

        // 2. A known non-persistent child moves too, without a persistence warning.
        val vmPlainCurrent = hostState("vm", listOf(vmPlainChild), placementEdits = true)
        val plain = placementConfirmation(parent, Placement.Backlog, listOf(macHost, vmPlainCurrent), "mac")
        assertEquals(setOf(ThreadKey("mac", parent.id), ThreadKey("vm", vmPlainChild.id)), plain?.familyKeys)
        assertEquals(emptyList(), plain?.unknownSubthreads)
        assertEquals(emptyList(), plain?.subthreads)

        // 3. Older descendant host without `placementEdits` omits `persistent` on the wire -> treated as unknown, not non-persistent.
        val vmOlderHost = hostState("vm", listOf(vmPlainChild), placementEdits = null)
        val olderBacklog = placementConfirmation(parent, Placement.Backlog, listOf(macHost, vmOlderHost), "mac")
        assertEquals(emptyList(), olderBacklog?.subthreads)
        assertEquals(listOf("VM Plain"), olderBacklog?.unknownSubthreads)

        // 4. Cached / offline / unsynced descendant host (even with placementEdits=true) -> treated as unknown.
        val vmCachedOffline = hostState("vm", listOf(vmPlainChild), placementEdits = true, online = false)
        val offlineBacklog = placementConfirmation(parent, Placement.Backlog, listOf(macHost, vmCachedOffline), "mac")
        assertEquals(listOf("VM Plain"), offlineBacklog?.unknownSubthreads)
        val vmUnsynced = hostState("vm", listOf(vmPlainChild), placementEdits = true, syncGeneration = 0)
        val unsyncedBacklog = placementConfirmation(parent, Placement.Backlog, listOf(macHost, vmUnsynced), "mac")
        assertEquals(listOf("VM Plain"), unsyncedBacklog?.unknownSubthreads)

        // 5. Descendant visible only via sidebarThreads (owning host absent) confirms conservatively.
        val macWithOfflineChild = hostState("mac", listOf(parent), sidebar = listOf(vmUnknownStub))
        val unknownBacklog = placementConfirmation(parent, Placement.Backlog, listOf(macWithOfflineChild), "mac")
        assertEquals(emptyList(), unknownBacklog?.subthreads)
        assertEquals(listOf("Offline Child"), unknownBacklog?.unknownSubthreads)
        assertEquals(
            setOf(ThreadKey("mac", parent.id), ThreadKey("vm-offline", vmUnknownStub.id)),
            unknownBacklog?.familyKeys,
        )

        // 6. Duplicate thread IDs on two hosts never cross-wire unrelated families.
        val macRoot = thread("dup-root", title = "Mac Root", placement = Placement.Active, status = ThreadStatus.Idle)
        val macChild = thread("mac-child", title = "Mac Child", placement = Placement.Active, status = ThreadStatus.Idle).copy(parent = "dup-root")
        val vmRoot = thread("dup-root", title = "VM Root", placement = Placement.Active, status = ThreadStatus.Idle)
        val vmChild =
            thread("vm-child", title = "VM Persistent Child", placement = Placement.Active, status = ThreadStatus.Idle)
                .copy(parent = "dup-root", persistent = ThreadPersistence(600))
        val dupHosts = listOf(hostState("mac", listOf(macRoot, macChild)), hostState("vm", listOf(vmRoot, vmChild)))
        val macFamily = familyPersistence("mac", "dup-root", dupHosts)
        assertEquals(setOf(ThreadKey("mac", "dup-root"), ThreadKey("mac", "mac-child")), macFamily.familyKeys)
        assertEquals(emptyList(), macFamily.persistentSubthreads)
        assertEquals(macFamily.familyKeys, placementConfirmation(macRoot, Placement.Backlog, dupHosts, "mac")?.familyKeys)
        val vmFamily = familyPersistence("vm", "dup-root", dupHosts)
        assertEquals(setOf(ThreadKey("vm", "dup-root"), ThreadKey("vm", "vm-child")), vmFamily.familyKeys)
        assertEquals(listOf("VM Persistent Child"), vmFamily.persistentSubthreads)

        // 7. Authoritative null parent on owning host's full row is never overwritten by a stale sidebar stub.
        val independentVmThread =
            thread("t-independent", title = "Now Independent", placement = Placement.Active, status = ThreadStatus.Idle)
                .copy(parent = null, persistent = ThreadPersistence(600))
        val staleSidebarStub =
            SidebarThread(
                id = independentVmThread.id,
                host = "vm",
                title = independentVmThread.title,
                placement = Placement.Active,
                position = 0,
                parent = parent.id,
                status = ThreadStatus.Idle,
                unread = false,
            )
        val macWithStaleStub = hostState("mac", listOf(parent), sidebar = listOf(staleSidebarStub))
        val vmWithIndependent = hostState("vm", listOf(independentVmThread))
        val detachedFamily = familyPersistence("mac", parent.id, listOf(macWithStaleStub, vmWithIndependent))
        assertEquals(setOf(ThreadKey("mac", parent.id)), detachedFamily.familyKeys)
        assertEquals(emptyList(), detachedFamily.persistentSubthreads)
        assertEquals(detachedFamily.familyKeys, placementConfirmation(parent, Placement.Backlog, listOf(macWithStaleStub, vmWithIndependent), "mac")?.familyKeys)

        // 8. Descendant confirmed retired in its owning host's retiredTitles is excluded despite a stale active sidebar stub.
        val retiredTitleChildId = "t-retired-title-child"
        val staleRetiredStub =
            SidebarThread(
                id = retiredTitleChildId,
                host = "vm",
                title = "Retired On Desktop",
                placement = Placement.Active,
                position = 0,
                parent = parent.id,
                status = ThreadStatus.Idle,
                unread = false,
            )
        val macWithStaleRetiredStub = hostState("mac", listOf(parent), sidebar = listOf(staleRetiredStub))
        val vmWithRetiredTitle =
            HostState(
                id = "vm",
                name = "vm",
                online = true,
                lastSeen = 0L,
                syncGeneration = 1,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        capabilities = Capabilities(placementEdits = true),
                        retiredTitles = mapOf(retiredTitleChildId to "Retired On Desktop"),
                    ),
            )
        val retiredTitleFamily = familyPersistence("mac", parent.id, listOf(macWithStaleRetiredStub, vmWithRetiredTitle))
        assertEquals(setOf(ThreadKey("mac", parent.id)), retiredTitleFamily.familyKeys)
        assertEquals(emptyList(), retiredTitleFamily.unknownSubthreads)
        assertEquals(retiredTitleFamily.familyKeys, placementConfirmation(parent, Placement.Backlog, listOf(macWithStaleRetiredStub, vmWithRetiredTitle), "mac")?.familyKeys)
    }
}
