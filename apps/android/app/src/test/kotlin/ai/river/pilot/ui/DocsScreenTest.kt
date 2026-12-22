package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppRoute
import ai.river.pilot.AppTab
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemRequest
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.MergeMethod
import ai.river.pilot.kit.MergeOutcome
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlanDetail
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WebSocketConnection
import android.app.Application
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.sp
import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class DocsScreenTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val hostId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private val pairing =
        DirectPairing(
            null,
            RiverPilotAddress.Iroh(
                "a".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.1:7842"),
            ),
            hostId,
            "Studio Mac",
            "dev-mac",
        )

    @After
    fun tearDown() {
        runBlocking { models.forEach { it.close() } }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private fun modelWithResponder(
        documentsSupported: Boolean?,
        capabilities: Capabilities = Capabilities(documents = documentsSupported),
        threads: List<RiverPilotThread> = emptyList(),
        items: List<Item> = emptyList(),
        pairings: List<DirectPairing> = listOf(pairing),
        onCall: suspend (name: String, args: JsonObject) -> JsonElement?,
    ): AppModel {
        PairingPreferences(app).saveAll(pairings)
        val snapshot =
            Snapshot(
                threads = threads,
                items = items,
                queued = emptyList(),
                alerts = emptyMap(),
                capabilities = capabilities,
            )
        val socket =
            object : WebSocketConnection {
                val incoming = Channel<String>(Channel.UNLIMITED)

                init {
                    incoming.trySend(
                        buildJsonObject {
                                put("type", "hosts")
                                putJsonArray("hosts") {
                                    add(
                                        buildJsonObject {
                                            put("id", hostId)
                                            put("name", "Studio Mac")
                                            put("protocol", 1)
                                            put("version", "1.0")
                                        }
                                    )
                                }
                            }
                            .toString()
                    )
                }

                override suspend fun send(text: String) {
                    val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                    if (frame["type"]?.jsonPrimitive?.content != "call") return
                    val id = frame["id"]?.jsonPrimitive?.long ?: return
                    val call = frame["call"]?.jsonPrimitive?.content ?: return
                    val args = frame["args"]?.jsonObject ?: buildJsonObject {}
                    val result =
                        when (call) {
                            "snapshot" ->
                                RiverPilotJson.parseToJsonElement(
                                    RiverPilotJson.encodeToString(snapshot)
                                )
                            else -> {
                                check(frame.getValue("host").jsonPrimitive.content == hostId)
                                onCall(call, args)
                            }
                        }
                    incoming.trySend(
                        buildJsonObject {
                                put("type", if (result != null) "result" else "error")
                                put("host", hostId)
                                put("id", id)
                                if (result != null) put("result", result)
                                else put("error", "Revision changed")
                            }
                            .toString()
                    )
                }

                override suspend fun receive(): String = incoming.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    incoming.close()
                }

                override val keepsItselfAlive: Boolean
                    get() = true
            }
        val relay =
            RelayClient(
                url = "wss://fixture.invalid/client",
                opener = { socket },
                dispatcher = Dispatchers.Default,
            )
        return track(AppModel(app, relayClient = relay)).also { it.chooseOrderingHost(hostId) }
    }

    private val owner =
        RiverPilotThread(
            "owner",
            "Shipping",
            "",
            "",
            Placement.Active,
            status = ThreadStatus.Idle,
            unread = false,
        )

    @Test
    fun briefAnswersOnlyTheOwningThreadsPendingQuestion() {
        val answers = CopyOnWriteArrayList<JsonObject>()
        val question = Question("choice", "Which route?", listOf("North", "South"))
        val pending =
            Item(
                id = "request",
                threadId = owner.id,
                kind = ItemKind.Question,
                text = question.question,
                state = ItemState.Pending,
                request = ItemRequest("request", true, listOf(question)),
            )
        val other = owner.copy(id = "other")
        val model =
            modelWithResponder(
                true,
                Capabilities(documents = true, questionBatches = true),
                listOf(owner, other),
                listOf(
                    pending,
                    pending.copy(id = "done", state = ItemState.Resolved),
                    pending.copy(id = "another", threadId = other.id),
                    pending.copy(id = "approval", kind = ItemKind.Approval),
                ),
            ) { call, args ->
                when (call) {
                    "read_brief" ->
                        buildJsonObject {
                            put("id", "route")
                            put("threadId", owner.id)
                            put("text", "Road conditions")
                        }
                    "answer_question" -> buildJsonObject {}.also { answers.add(args) }
                    else -> buildJsonObject {}
                }
            }
        model.openBrief(hostId, "route")
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled {
            compose.onAllNodes(hasTestTag("brief-detail")).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("answer").assertIsNotEnabled()
        compose.onNodeWithTag("option-North").performScrollTo().performClick()
        assertEquals(0, answers.size)
        compose.onNodeWithTag("answer").performScrollTo().performClick()
        settled { answers.isNotEmpty() }
        val sent = answers.single()
        assertEquals(owner.id, sent.getValue("threadId").jsonPrimitive.content)
        assertEquals(pending.id, sent.getValue("id").jsonPrimitive.content)
        val choice = sent.getValue("answers").jsonObject.getValue(question.id).jsonObject
        assertEquals(
            RiverPilotJson.parseToJsonElement("""["North"]"""),
            choice.getValue("selected"),
        )
    }

    @Test
    fun buildOnlySendsConfirmedRevisionAndReloadsAfterRefusal() {
        val calls = CopyOnWriteArrayList<JsonObject>()
        val release = CompletableDeferred<Unit>()
        val plan = PlanDetail("p", "Review", state = "active", threadId = owner.id, revision = 7)
        val model =
            modelWithResponder(
                true,
                Capabilities(documents = true, buildPlan = true),
                listOf(owner),
            ) { call, args ->
                when (call) {
                    "plan" ->
                        RiverPilotJson.parseToJsonElement(
                            RiverPilotJson.encodeToString(
                                plan.copy(revision = if (calls.isEmpty()) 7 else 8)
                            )
                        )
                    "build_plan" -> {
                        calls.add(args)
                        if (calls.size == 1) {
                            release.await()
                            null
                        } else
                            buildJsonObject {
                                put("id", "p")
                                put("threadId", owner.id)
                                put("builtRevision", 8)
                            }
                    }
                    else -> buildJsonObject {}
                }
            }
        model.openPlan(hostId, "p")
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { compose.onAllNodes(hasTestTag("plan-build")).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("plan-build").performClick()
        compose.onNodeWithTag("plan-build-cancel").performClick()
        assertEquals(0, calls.size)
        val generation = model.store.host(hostId)!!.syncGeneration
        val target = model.docs.buildTarget(model.store, hostId, generation, plan)!!
        assertNull(model.docs.buildTarget(model.store, hostId, generation - 1, plan))
        assertNull(
            model.docs.buildTarget(model.store, hostId, generation, plan.copy(threadId = "other"))
        )
        assertNull(
            model.docs.buildTarget(model.store, hostId, generation, plan.copy(host = "foreign"))
        )
        assertNull(
            model.docs.buildTarget(model.store, hostId, generation, plan.copy(revision = null))
        )
        compose.onNodeWithTag("plan-build").performClick()
        compose.onNodeWithTag("plan-build-confirm").performClick()
        settled { calls.size == 1 }
        compose.onNodeWithTag("plan-build").assertIsNotEnabled()
        compose.runOnUiThread { model.buildPlan(plan, target) }
        assertEquals(
            buildJsonObject {
                put("id", "p")
                put("threadId", "owner")
                put("revision", 7)
            },
            calls.single(),
        )
        release.complete(Unit)
        settled {
            compose
                .onAllNodes(androidx.compose.ui.test.hasText("Revision 8", substring = true))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        assertEquals(1, calls.size)
        compose.onNodeWithTag("plan-build").performClick()
        compose.onNodeWithTag("plan-build-confirm").performClick()
        settled { calls.size == 2 }
        assertEquals(8L, calls.last().getValue("revision").jsonPrimitive.long)
        settled {
            model.docs.state(hostId).builds["p"]?.status ==
                ai.river.pilot.kit.BuildAttempt.Status.Accepted
        }
    }

    @Test
    fun readingDocumentsAndDashboardDoesNotGrantBuildMergeOrLogAccess() {
        val requests = CopyOnWriteArrayList<String>()
        val plan = PlanDetail("p", "Review", state = "active", threadId = owner.id, revision = 7)
        val model =
            modelWithResponder(
                true,
                Capabilities(documents = true, dashboard = true),
                listOf(owner),
            ) { call, args ->
                when (call) {
                    "plan" -> RiverPilotJson.parseToJsonElement(RiverPilotJson.encodeToString(plan))
                    "dashboard" ->
                        RiverPilotJson.parseToJsonElement(
                            """{
                    "prs":[{"id":"row","url":"https://github.com/example/demo/pull/19","number":19,
                    "state":"open","title":"Show checks","threadId":"owner","threadTitle":"Shipping",
                    "autoMerge":false,"checkDetails":[{"name":"test","state":"failed"}]}],
                    "history":[],"totalPRs":1,"moreHistory":false,"truncated":false
                }"""
                        )
                    else -> {
                        if (call in setOf("build_plan", "merge_pr", "pr_check_log"))
                            requests.add("$call $args")
                        buildJsonObject {}
                    }
                }
            }
        model.openPlan(hostId, "p")
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled {
            hostId in model.dashboard.currentGenerations.value &&
                compose.onAllNodes(hasTestTag("plan-build")).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("plan-build").assertIsNotEnabled()
        val row = model.dashboard.pullRequests(model.store).single()
        assertNull(model.dashboard.target(row, model.store))
        compose.runOnUiThread { model.selectedPR = row }
        compose.onNodeWithTag("pr-merge").assertIsNotEnabled()
        compose.onNodeWithTag("pr-check-0").performScrollTo().assertIsNotEnabled()
        compose.onNodeWithText("Open in browser").performScrollTo().assertIsDisplayed()
        assertEquals(emptyList<String>(), requests)
    }

    @Test
    fun pullRequestShowsFailedStepsThenConfirmsOneRebaseAndPreservesQueueResult() {
        val url = "https://github.com/example/demo/pull/19"
        val merges = CopyOnWriteArrayList<JsonObject>()
        val logs = CopyOnWriteArrayList<JsonObject>()
        val release = CompletableDeferred<Unit>()
        val board =
            RiverPilotJson.parseToJsonElement(
                """{
            "prs":[{"id":"row","url":"$url","number":19,"state":"open","title":"Show checks",
            "threadId":"owner","threadTitle":"Shipping","autoMerge":false,"checkDetails":[
                {"name":"test","state":"failed","required":false}, {"name":"lint","state":"passed","required":true}, {"name":42,"required":"bad"}]}],
            "history":[],"totalPRs":1,"moreHistory":false,"truncated":false
        }"""
            )
        val model =
            modelWithResponder(
                null,
                Capabilities(dashboard = true, mergePr = true),
                listOf(owner),
            ) { call, args ->
                when (call) {
                    "dashboard" -> board
                    "pr_check_log" -> {
                        logs.add(args)
                        buildJsonObject {
                            put("check", "test")
                            put("log", "\u001b[31mFailure\u001b[0m\r\nstep 2")
                        }
                    }
                    "merge_pr" -> {
                        merges.add(args)
                        release.await()
                        buildJsonObject { put("outcome", "queued") }
                    }
                    else -> buildJsonObject {}
                }
            }
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { hostId in model.dashboard.currentGenerations.value }
        val row = model.dashboard.pullRequests(model.store).single()
        val target = model.dashboard.target(row, model.store)!!
        assertNull(
            model.dashboard.target(row.copy(pr = row.pr.copy(url = "$url/files")), model.store)
        )
        assertNull(
            model.dashboard.target(row.copy(pr = row.pr.copy(threadHost = "foreign")), model.store)
        )
        compose.runOnUiThread {
            model.mergePR(target.copy(ownerGeneration = 0), MergeMethod.Squash)
        }
        compose.onNodeWithTag("tab-PullRequests").performClick()
        compose.onNodeWithTag("pr-row").performClick()
        compose.onNodeWithTag("pr-check-0").performScrollTo().performClick()
        settled {
            compose.onAllNodes(hasTestTag("pr-check-log")).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithText("Failure").assertIsDisplayed()
        assertEquals(
            buildJsonObject {
                put("threadId", "owner")
                put("url", url)
                put("check", "test")
            },
            logs.single(),
        )
        compose.onNodeWithTag("pr-detail-done").performClick()
        compose.onNodeWithTag("pr-merge").performClick()
        compose.onNodeWithTag("pr-method-rebase").performClick()
        assertEquals(0, merges.size)
        compose.onNodeWithTag("pr-merge-confirm").performClick()
        settled { merges.size == 1 }
        compose.runOnUiThread { model.mergePR(target, MergeMethod.Merge) }
        compose.onNodeWithTag("pr-merge").assertIsNotEnabled()
        release.complete(Unit)
        settled { model.dashboard.merges.value[url]?.outcome == MergeOutcome.Queued }
        compose.onNodeWithTag("pr-merge-result").assertIsDisplayed()
        assertEquals(
            buildJsonObject {
                put("threadId", "owner")
                put("url", url)
                put("method", "rebase")
            },
            merges.single(),
        )
        assertEquals("queued", model.dashboard.pullRequests(model.store).single().pr.mergeQueue)
    }

    @Test
    fun anUnannouncedPairingPreventsAnAllComputersEmptyStateButNotASingleComputerResult() {
        val other =
            pairing.copy(
                hostId = "22222222-2222-4222-8222-222222222222",
                hostName = "Office",
                iroh = pairing.iroh!!.copy(endpointId = "b".repeat(64)),
            )
        val model =
            modelWithResponder(
                null,
                Capabilities(dashboard = true),
                pairings = listOf(pairing, other),
            ) { call, _ ->
                if (call == "dashboard")
                    RiverPilotJson.parseToJsonElement(
                        """{"prs":[],"history":[],"totalPRs":0,"moreHistory":false,"truncated":false}"""
                    )
                else null
            }
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.host(hostId)?.hasCurrentSnapshot == true }
        compose.onNodeWithTag("tab-PullRequests").performClick()
        settled { hostId in model.dashboard.currentGenerations.value }
        compose.onNodeWithTag("prs-empty").assertIsDisplayed()
        compose.runOnIdle { model.chooseOrderingHost(ai.river.pilot.kit.ThreadGrouping.ALL_HOSTS) }
        compose.onNodeWithText("Waiting for Office to reconnect.").assertIsDisplayed()
        compose.onNodeWithTag("prs-empty").assertDoesNotExist()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithText("Waiting for Office to reconnect.").assertIsDisplayed()
        compose.onNodeWithTag("history-empty").assertDoesNotExist()
        compose.runOnIdle { model.chooseOrderingHost(hostId) }
        compose.onNodeWithTag("history-empty").assertIsDisplayed()
    }

    @Test
    fun emptyStateWaitsForHostAnswerBeforeShowingIllustratedEmptyForPlansAndBriefs() {
        val gate = CompletableDeferred<Unit>()
        val model =
            modelWithResponder(documentsSupported = true) { call, _ ->
                if (call == "plans") {
                    gate.await()
                    buildJsonObject {
                        putJsonArray("plans") {}
                        putJsonArray("threads") {}
                    }
                } else {
                    buildJsonObject { putJsonArray("briefs") {} }
                }
            }
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(hostId)?.hasCurrentSnapshot == true }
        compose.onNodeWithTag("tab-Docs").performClick().assertIsSelected()
        compose.waitForIdle()

        // While the computer has not answered yet, show Loading and never flash "No plans yet".
        compose.onNodeWithTag("docs-loading").assertIsDisplayed()
        compose.onNodeWithTag("docs-empty").assertDoesNotExist()
        compose.onNodeWithText("No plans yet").assertDoesNotExist()

        // Once the computer answers empty, show the illustrated empty state for Plans and Briefs.
        gate.complete(Unit)
        settled { model.docs.state(hostId).loaded }
        compose.waitForIdle()
        compose.onNodeWithTag("docs-empty").assertIsDisplayed()
        compose.onNodeWithText("No plans yet").assertIsDisplayed()

        compose.onNodeWithTag("docs-briefs").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("docs-empty").assertIsDisplayed()
        compose.onNodeWithText("No briefs yet").assertIsDisplayed()
    }

    @Test
    fun olderDaemonWithoutDocumentsCapabilityShowsUpdateMessageWithoutRpc() {
        val docCalls = AtomicInteger()
        val model =
            modelWithResponder(documentsSupported = null) { call, _ ->
                if (call == "plans" || call == "read_brief") docCalls.incrementAndGet()
                buildJsonObject {}
            }
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(hostId)?.hasCurrentSnapshot == true }
        compose.onNodeWithTag("tab-Docs").performClick().assertIsSelected()
        compose.waitForIdle()

        compose.onNodeWithTag("docs-unsupported").assertIsDisplayed()
        compose.onNodeWithText("Update your computer").assertIsDisplayed()
        assertEquals(0, docCalls.get())
    }

    @Test
    fun docsGridLazilyReadsAndCachesPreviewsAndOpensPlanAndBriefReaders() {
        val planReadCalls = AtomicInteger()
        val briefReadCalls = AtomicInteger()
        val model =
            modelWithResponder(documentsSupported = true) { call, args ->
                when (call) {
                    "plans" ->
                        buildJsonObject {
                            putJsonArray("plans") {
                                add(
                                    buildJsonObject {
                                        put("id", "plan-steps")
                                        put("kind", "plan")
                                        put("title", "Fix the loss spike")
                                        put("state", "active")
                                        put("revision", 2)
                                        put("threadId", "doc-thread")
                                        put("at", "2026-12-01T09:00:00.000Z")
                                        putJsonObject("tasks") {
                                            put("done", 1)
                                            put("total", 3)
                                        }
                                    }
                                )
                                add(
                                    buildJsonObject {
                                        put("id", "plan-trashed")
                                        put("kind", "plan")
                                        put("title", "Trashed plan")
                                        put("trashed", true)
                                    }
                                )
                            }
                            putJsonArray("threads") {
                                add(
                                    buildJsonObject {
                                        put("id", "doc-thread")
                                        put("title", "Fix loss spike")
                                    }
                                )
                            }
                        }
                    "plan" -> {
                        planReadCalls.incrementAndGet()
                        buildJsonObject {
                            put("id", "plan-steps")
                            put("title", "Fix the loss spike")
                            put("state", "active")
                            put("summary", "Locate the repeating shard.")
                            put("text", "Find the step, then the shard.")
                            putJsonArray("todos") {
                                add(
                                    buildJsonObject {
                                        put("id", "1")
                                        put("content", "Reproduce from the checkpoint")
                                        put("status", "completed")
                                    }
                                )
                                add(
                                    buildJsonObject {
                                        put("id", "2")
                                        put("content", "Lower the warmup")
                                        put("status", "in_progress")
                                    }
                                )
                                add(
                                    buildJsonObject {
                                        put("id", "3")
                                        put("content", "Dropped step")
                                        put("status", "cancelled")
                                    }
                                )
                            }
                        }
                    }
                    "read_brief" -> {
                        val id = args["id"]?.jsonPrimitive?.content
                        if (id == null) {
                            buildJsonObject {
                                putJsonArray("briefs") {
                                    add(
                                        buildJsonObject {
                                            put("id", "brief-text")
                                            put("title", "Why the loss spiked")
                                            put("summary", "One shard repeats.")
                                            put("revision", 1)
                                            put("threadId", "doc-thread")
                                            put("at", "2026-12-01T10:00:00.000Z")
                                        }
                                    )
                                }
                            }
                        } else {
                            briefReadCalls.incrementAndGet()
                            buildJsonObject {
                                put("id", "brief-text")
                                put("title", "Why the loss spiked")
                                put("summary", "One shard repeats.")
                                put("text", "The spike starts when **one shard** repeats.")
                            }
                        }
                    }
                    else -> buildJsonObject {}
                }
            }

        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.host(hostId)?.hasCurrentSnapshot == true }

        // Open Docs tab -> Plans grid appears, trashed plan omitted, preview loaded lazily.
        compose.onNodeWithTag("tab-Docs").performClick().assertIsSelected()
        settled {
            model.docs.state(hostId).loaded && model.docs.state(hostId).previews.isNotEmpty()
        }
        compose.waitForIdle()

        compose.onNodeWithTag("tab-Docs").assertContentDescriptionContains("Documents")
        compose.onNodeWithText("Documents").assertDoesNotExist()
        compose
            .onNodeWithTag("plan-plan-steps")
            .assertIsDisplayed()
            .assertContentDescriptionContains("1 of 3", substring = true)
        val first = compose.onNodeWithText("Reproduce from the checkpoint", useUnmergedTree = true)
        val second = compose.onNodeWithText("Lower the warmup", useUnmergedTree = true)
        val layouts = mutableListOf<TextLayoutResult>()
        first.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        assertTrue(layouts.single().layoutInput.style.fontSize >= 12.sp)
        val firstBounds = first.fetchSemanticsNode().boundsInRoot
        val secondBounds = second.fetchSemanticsNode().boundsInRoot
        assertEquals(firstBounds.left, secondBounds.left)
        assertTrue(firstBounds.bottom <= secondBounds.top)
        compose.onNodeWithTag("plan-plan-trashed").assertDoesNotExist()
        assertEquals(1, planReadCalls.get())
        assertEquals(0, briefReadCalls.get())

        // Tapping the plan card opens PlanDetailScreen; Back returns to the Docs grid.
        compose.onNodeWithTag("plan-plan-steps").performClick()
        compose.waitForIdle()
        assertEquals(AppRoute.Plan(hostId, "plan-steps"), model.currentRoute)
        settled {
            compose
                .onAllNodes(androidx.compose.ui.test.hasTestTag("plan-detail"))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText("Locate the repeating shard.").assertIsDisplayed()
        compose.onNodeWithText("Reproduce from the checkpoint").assertIsDisplayed()
        compose.onNodeWithText("Lower the warmup").assertIsDisplayed()
        compose.onNodeWithText("Dropped step").assertIsDisplayed()
        compose.onNodeWithText("Find the step, then the shard.").assertIsDisplayed()

        compose.onNodeWithTag("doc-back").performClick()
        compose.waitForIdle()
        assertNull(model.currentRoute)
        assertEquals(AppTab.Docs, model.selectedTab)
        compose.onNodeWithTag("plan-plan-steps").assertIsDisplayed()

        // Switch to Briefs -> lazily reads brief preview and opens BriefDetailScreen.
        compose.onNodeWithTag("docs-briefs").performClick()
        settled { briefReadCalls.get() == 1 }
        compose.waitForIdle()
        compose.onNodeWithTag("brief-brief-text").assertIsDisplayed().performClick()
        compose.waitForIdle()
        assertEquals(AppRoute.Brief(hostId, "brief-text"), model.currentRoute)
        settled {
            compose
                .onAllNodes(androidx.compose.ui.test.hasTestTag("brief-detail"))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText("One shard repeats.").assertIsDisplayed()
        compose.onNodeWithText("The spike starts when one shard repeats.").assertIsDisplayed()

        compose.onNodeWithTag("doc-back").performClick()
        compose.waitForIdle()
        assertNull(model.currentRoute)
        compose.onNodeWithTag("brief-brief-text").assertIsDisplayed()
    }

    @Test
    fun coldRestoredPlanReaderWaitsForSnapshotAndLoadsAutomatically() {
        val model =
            modelWithResponder(documentsSupported = true) { call, _ ->
                if (call == "plan") {
                    buildJsonObject {
                        put("id", "restored-plan")
                        put("title", "Restored Plan")
                        put("summary", "Loaded after snapshot arrived.")
                    }
                } else {
                    buildJsonObject {}
                }
            }
        // Push the plan route BEFORE store.start(), simulating cold process restoration.
        model.select(AppTab.Docs)
        model.openPlan(hostId, "restored-plan")

        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        compose.waitForIdle()
        // Before snapshot arrives, no premature unsupported error is shown.
        compose.onNodeWithTag("doc-detail-error").assertDoesNotExist()

        // Once the store starts and snapshot arrives, the reader loads automatically.
        compose.runOnUiThread { model.store.start() }
        settled {
            compose
                .onAllNodes(androidx.compose.ui.test.hasTestTag("plan-detail"))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText("Loaded after snapshot arrived.").assertIsDisplayed()
    }

    @Test
    fun desktopInitiatedRevocationClearsDocsCache() {
        PairingPreferences(app).saveAll(listOf(pairing))
        val firstDrop = CompletableDeferred<Unit>()
        var attempts = 0
        val snapshot =
            Snapshot(
                threads = emptyList(),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                capabilities = Capabilities(documents = true),
            )
        val model =
            track(
                AppModel(
                    app,
                    routes = {
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission {
                                val current = ++attempts
                                if (current > 1) {
                                    throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
                                }
                                val socket =
                                    object : WebSocketConnection {
                                        val incoming = Channel<String>(Channel.UNLIMITED)

                                        init {
                                            incoming.trySend(
                                                buildJsonObject {
                                                        put("type", "hosts")
                                                        putJsonArray("hosts") {
                                                            add(
                                                                buildJsonObject {
                                                                    put("id", hostId)
                                                                    put("name", "Studio Mac")
                                                                    put("protocol", 1)
                                                                    put("version", "1.0")
                                                                }
                                                            )
                                                        }
                                                    }
                                                    .toString()
                                            )
                                        }

                                        override suspend fun send(text: String) {
                                            val frame =
                                                RiverPilotJson.parseToJsonElement(text).jsonObject
                                            if (frame["type"]?.jsonPrimitive?.content != "call")
                                                return
                                            val id = frame["id"]?.jsonPrimitive?.long ?: return
                                            val call =
                                                frame["call"]?.jsonPrimitive?.content ?: return
                                            val result =
                                                when (call) {
                                                    "snapshot" ->
                                                        RiverPilotJson.parseToJsonElement(
                                                            RiverPilotJson.encodeToString(snapshot)
                                                        )
                                                    "plans" ->
                                                        buildJsonObject {
                                                            putJsonArray("plans") {
                                                                add(
                                                                    buildJsonObject {
                                                                        put("id", "secret-plan")
                                                                        put("kind", "plan")
                                                                        put("title", "Private Plan")
                                                                    }
                                                                )
                                                            }
                                                            putJsonArray("threads") {}
                                                        }
                                                    "read_brief" ->
                                                        buildJsonObject {
                                                            putJsonArray("briefs") {}
                                                        }
                                                    else -> buildJsonObject {}
                                                }
                                            incoming.trySend(
                                                buildJsonObject {
                                                        put("type", "result")
                                                        put("host", hostId)
                                                        put("id", id)
                                                        put("result", result)
                                                    }
                                                    .toString()
                                            )
                                        }

                                        override suspend fun receive(): String {
                                            val next = incoming.tryReceive().getOrNull()
                                            if (next != null) return next
                                            if (firstDrop.isCompleted) throw IOException("dropped")
                                            return try {
                                                incoming.receive()
                                            } catch (_: Exception) {
                                                throw IOException("closed")
                                            }
                                        }

                                        override suspend fun ping() = Unit

                                        override fun close() {
                                            incoming.close()
                                        }

                                        override val keepsItselfAlive: Boolean = true
                                    }
                                firstDrop.invokeOnCompletion { socket.close() }
                                return Admission(socket, pairing)
                            }
                        }
                    },
                    timing = fastRelayTiming,
                )
            )
        model.chooseOrderingHost(hostId)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.host(hostId)?.hasCurrentSnapshot == true }

        compose.onNodeWithTag("tab-Docs").performClick()
        settled { model.docs.state(hostId).plans.any { it.id == "secret-plan" } }

        // Simulate desktop-initiated disconnection (drop socket -> reconnect returns 4001 revoked).
        firstDrop.complete(Unit)
        settled { model.pairings.isEmpty() }
        assertEquals(false, model.docs.state(hostId).loaded)
        assertEquals(emptyList<String>(), model.docs.state(hostId).plans.map { it.id })
    }
}
