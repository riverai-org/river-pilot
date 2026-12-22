package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

class DocumentsTest {
    private fun snapshotWithDocuments(supported: Boolean?): JsonObject {
        val snapshot = Fixtures.snapshotJson()
        val baseCaps = snapshot.getValue("capabilities").jsonObject
        val updatedCaps =
            if (supported == null) JsonObject(baseCaps - "documents")
            else JsonObject(baseCaps + ("documents" to JsonPrimitive(supported)))
        return JsonObject(snapshot + ("capabilities" to updatedCaps))
    }

    @Test
    fun formerOwnerOmitsUnstampedPlanReplicasButKeepsTaggedPeerPlans() {
        val response =
            RiverPilotJson.parseToJsonElement(
                """{"threads":[{"id":"t","host":"mini","title":"Moved"}],
               "plans":[{"id":"p","threadId":"t"}, {"id":"peer","host":"mini","threadId":"t"}]}"""
            )
        val desk = DocumentsDecoder.decodePlans(response, "desk")
        val mini = DocumentsDecoder.decodePlans(response, "mini")
        assertEquals(listOf("peer"), desk.plans.map { it.id })
        assertEquals("Moved", desk.plans.single().threadTitle)
        assertEquals(listOf("p", "peer"), mini.plans.map { it.id })
    }

    @Test
    fun decodesPlansAndBriefsResolvesThreadsAndOmitsTrashed() {
        val plansPayload = buildJsonObject {
            putJsonArray("plans") {
                add(
                    buildJsonObject {
                        put("id", "plan-1")
                        put("kind", "plan")
                        put("title", "Fix the loss spike")
                        put("state", "active")
                        put("threadId", "t-1")
                        put("revision", 2)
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
                        put("title", "Deleted plan")
                        put("trashed", true)
                    }
                )
                add(
                    buildJsonObject {
                        put("id", "brief-in-plans")
                        put("kind", "brief")
                        put("title", "Brief row inside plans")
                    }
                )
                add(
                    buildJsonObject {
                        put("id", "plan-legacy")
                        put("name", "Legacy name")
                        put("overview", "Legacy overview")
                        put("threadId", "t-2")
                    }
                )
            }
            putJsonArray("threads") {
                add(
                    buildJsonObject {
                        put("id", "t-1")
                        put("title", "Loss spike thread")
                    }
                )
                add(
                    buildJsonObject {
                        put("id", "t-2")
                        put("title", "Legacy thread")
                    }
                )
            }
        }

        val decodedPlans = DocumentsDecoder.decodePlans(plansPayload)
        assertEquals(2, decodedPlans.plans.size)
        val first = decodedPlans.plans[0]
        assertEquals("plan-1", first.id)
        assertEquals("Fix the loss spike", first.title)
        assertEquals("Loss spike thread", first.threadTitle)
        assertEquals(DocProgress(done = 1, total = 3), first.tasks)
        assertEquals(2.0, first.revision)
        assertEquals("2026-12-01T09:00:00.000Z", first.at)

        val legacy = decodedPlans.plans[1]
        assertEquals("plan-legacy", legacy.id)
        assertEquals("Legacy name", legacy.title)
        assertEquals("Legacy overview", legacy.summary)
        assertEquals("Legacy thread", legacy.threadTitle)

        val briefsPayload = buildJsonObject {
            putJsonArray("briefs") {
                add(
                    buildJsonObject {
                        put("id", "brief-1")
                        put("title", "Why the loss spiked")
                        put("summary", "One shard repeats.")
                        put("threadId", "t-1")
                        put("revision", 1)
                        put("at", "2026-12-01T10:00:00.000Z")
                    }
                )
                add(
                    buildJsonObject {
                        put("id", "brief-trashed")
                        put("title", "Deleted brief")
                        put("trashed", true)
                    }
                )
            }
        }
        val briefs = DocumentsDecoder.decodeBriefs(briefsPayload, decodedPlans.threadIndex)
        assertEquals(1, briefs.size)
        assertEquals("brief-1", briefs[0].id)
        assertEquals("Loss spike thread", briefs[0].threadTitle)
        assertEquals("One shard repeats.", briefs[0].summary)
    }

    @Test
    fun decodesBareArraysAndObjectThreadMaps() {
        val objectMapPlans = buildJsonObject {
            putJsonArray("items") {
                add(
                    buildJsonObject {
                        put("id", "p1")
                        put("title", "One")
                        put("threadId", "th-a")
                    }
                )
                add(
                    buildJsonObject {
                        put("id", "p2")
                        put("title", "Two")
                        put("threadId", "th-b")
                    }
                )
            }
            putJsonObject("threads") {
                put("th-a", "Direct string title")
                putJsonObject("th-b") { put("title", "Nested object title") }
            }
        }
        val decoded = DocumentsDecoder.decodePlans(objectMapPlans)
        assertEquals(
            listOf("Direct string title", "Nested object title"),
            decoded.plans.map { it.threadTitle },
        )

        val bareBriefs = buildJsonArray {
            add(
                buildJsonObject {
                    put("id", "b1")
                    put("title", "Bare brief")
                }
            )
            add(
                buildJsonObject {
                    put("id", "b2")
                    put("title", "Trashed bare brief")
                    put("trashed", true)
                }
            )
        }
        assertEquals(listOf("b1"), DocumentsDecoder.decodeBriefs(bareBriefs).map { it.id })
        assertNull(DocumentsDecoder.decodePlanDetail(JsonNull))
        assertNull(
            DocumentsDecoder.decodeBriefDetail(
                buildJsonObject {
                    put("id", "b2")
                    put("trashed", true)
                }
            )
        )
    }

    @Test
    fun longPlanPreviewIncludesTheActiveStepBeyondTheFirstEightTasks() {
        val completed = (1..8).map { PlanTask("$it", "Step $it", "completed") }
        val active = PlanTask("9", "Review results", "in_progress")
        val tasks = completed + active + PlanTask("10", "Publish", "pending")
        assertEquals(listOf(completed.last(), active), DocPreview.build("Report", tasks).steps)
        assertEquals(completed.takeLast(2), DocPreview.build("Report", completed).steps)
    }

    @Test
    fun previewFiltersCancelledStepsAndExtractsMarkdownLines() {
        val stepPreview =
            DocPreview.build(
                title = "Fix the loss spike",
                steps =
                    listOf(
                        PlanTask("1", "Reproduce", "completed"),
                        PlanTask("2", "Dropped step", "cancelled"),
                        PlanTask("3", "Lower warmup", "in_progress"),
                    ),
                text = "Ignored when steps exist.",
            )
        assertEquals(listOf("1", "3"), stepPreview.steps.map { it.id })
        assertTrue(stepPreview.lines.isEmpty())

        val markdownPreview =
            DocPreview.build(
                title = "Why the loss spiked",
                text =
                    """
                    # Why the loss spiked

                    The spike starts when **one shard** repeats.

                    ## Details

                    - Router norms rise first
                    - Every layer follows

                    ---

                    | Layer | Delta |
                    | --- | --- |
                    | L1 | +4.2 |
                    """
                        .trimIndent(),
            )
        assertTrue(markdownPreview.steps.isEmpty())
        assertEquals(
            listOf(
                DocPreview.Line("The spike starts when one shard repeats.", heading = false),
                DocPreview.Line("Details", heading = true),
                DocPreview.Line("• Router norms rise first", heading = false),
                DocPreview.Line("• Every layer follows", heading = false),
                DocPreview.Line("Layer  Delta", heading = false),
                DocPreview.Line("L1  +4.2", heading = false),
            ),
            markdownPreview.lines,
        )
    }

    @Test
    fun olderDaemonWithoutDocumentsCapabilityRefusesWithoutRpc() = runTest {
        val calls = mutableListOf<String>()
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val name = frame.getValue("call").jsonPrimitive.content
                    calls += name
                    when (name) {
                        "snapshot" ->
                            FakeHost.result(frame, snapshotWithDocuments(supported = null))
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        assertFailsWith<StoreError.DocumentsUnsupported> {
            harness.store.listDocuments(Fixtures.MAC)
        }
        assertFailsWith<StoreError.DocumentsUnsupported> { harness.store.plan(Fixtures.MAC, "p1") }
        assertFailsWith<StoreError.DocumentsUnsupported> { harness.store.brief(Fixtures.MAC, "b1") }
        assertFalse("plans" in calls)
        assertFalse("plan" in calls)
        assertFalse("read_brief" in calls)
    }

    @Test
    fun docsStoreCachesPreviewsPerVersionInvalidatesOnRevisionAndFallsBackOnError() = runTest {
        var revision = 1
        var planReadCalls = 0
        var failBriefRead = false
        val harness =
            Harness(
                this,
                responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" ->
                            FakeHost.result(frame, snapshotWithDocuments(supported = true))
                        "plans" ->
                            FakeHost.result(
                                frame,
                                buildJsonObject {
                                    putJsonArray("plans") {
                                        add(
                                            buildJsonObject {
                                                put("id", "plan-1")
                                                put("kind", "plan")
                                                put("title", "Fix spike")
                                                put("state", "active")
                                                put("threadId", "th-1")
                                                put("revision", revision)
                                                put("at", "2026-12-01T09:00:00Z")
                                                putJsonObject("tasks") {
                                                    put("done", 1)
                                                    put("total", 2)
                                                }
                                            }
                                        )
                                    }
                                    putJsonArray("threads") {
                                        add(
                                            buildJsonObject {
                                                put("id", "th-1")
                                                put("title", "Spike thread")
                                            }
                                        )
                                    }
                                },
                            )
                        "plan" -> {
                            planReadCalls += 1
                            FakeHost.result(
                                frame,
                                buildJsonObject {
                                    put("id", "plan-1")
                                    put("title", "Fix spike")
                                    putJsonArray("todos") {
                                        add(
                                            buildJsonObject {
                                                put("id", "s1")
                                                put("content", "Step rev $revision")
                                                put("status", "completed")
                                            }
                                        )
                                    }
                                },
                            )
                        }
                        "read_brief" -> {
                            val id = frame["args"]?.jsonObject?.get("id")?.jsonPrimitive?.content
                            if (id == null) {
                                FakeHost.result(
                                    frame,
                                    buildJsonObject {
                                        putJsonArray("briefs") {
                                            add(
                                                buildJsonObject {
                                                    put("id", "brief-1")
                                                    put("title", "Brief title")
                                                    put("summary", "Fallback summary")
                                                    put("threadId", "th-1")
                                                    put("revision", 1)
                                                    put("at", "2026-12-01T10:00:00Z")
                                                }
                                            )
                                        }
                                    },
                                )
                            } else if (failBriefRead) {
                                FakeHost.error(frame, "unavailable")
                            } else {
                                FakeHost.result(
                                    frame,
                                    buildJsonObject {
                                        put("id", "brief-1")
                                        put("title", "Brief title")
                                        put("text", "Full brief text.")
                                    },
                                )
                            }
                        }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val docs = DocsStore()
        assertFalse(docs.state(Fixtures.MAC).loaded)

        docs.refresh(harness.store, Fixtures.MAC)
        val firstState = docs.state(Fixtures.MAC)
        assertTrue(firstState.loaded)
        assertEquals(1, firstState.plans.size)
        assertEquals(1, firstState.briefs.size)

        val planCardV1 = DocCard.fromPlan(firstState.plans.single())
        docs.loadPreview(harness.store, Fixtures.MAC, DocSegment.Plans, planCardV1)
        docs.loadPreview(harness.store, Fixtures.MAC, DocSegment.Plans, planCardV1)
        assertEquals(1, planReadCalls)
        assertEquals(
            "Step rev 1",
            docs
                .state(Fixtures.MAC)
                .preview(DocSegment.Plans, planCardV1.version)
                ?.steps
                ?.single()
                ?.content,
        )

        // When a document's revision changes, refresh evicts the old preview and loadPreview reads
        // the new one.
        revision = 2
        docs.refresh(harness.store, Fixtures.MAC)
        val planCardV2 = DocCard.fromPlan(docs.state(Fixtures.MAC).plans.single())
        assertNull(docs.state(Fixtures.MAC).preview(DocSegment.Plans, planCardV1.version))
        docs.loadPreview(harness.store, Fixtures.MAC, DocSegment.Plans, planCardV2)
        assertEquals(2, planReadCalls)
        assertEquals(
            "Step rev 2",
            docs
                .state(Fixtures.MAC)
                .preview(DocSegment.Plans, planCardV2.version)
                ?.steps
                ?.single()
                ?.content,
        )

        // A failed preview read falls back to the card's summary.
        failBriefRead = true
        val briefCard = DocCard.fromBrief(docs.state(Fixtures.MAC).briefs.single())
        docs.loadPreview(harness.store, Fixtures.MAC, DocSegment.Briefs, briefCard)
        val fallback = docs.state(Fixtures.MAC).preview(DocSegment.Briefs, briefCard.version)
        assertNotNull(fallback)
        assertEquals(listOf(DocPreview.Line("Fallback summary")), fallback.lines)

        // Forgetting the host clears all cached documents and previews.
        docs.forget(Fixtures.MAC)
        assertFalse(docs.state(Fixtures.MAC).loaded)
        assertTrue(docs.state(Fixtures.MAC).previews.isEmpty())
    }

    @Test
    fun malformedListResponsesThrowAndDoNotClaimEmptyLibrary() = runTest {
        assertFailsWith<MalformedDocumentsException> { DocumentsDecoder.decodePlans(JsonNull) }
        assertFailsWith<MalformedDocumentsException> {
            DocumentsDecoder.decodePlans(buildJsonObject {})
        }
        assertFailsWith<MalformedDocumentsException> {
            DocumentsDecoder.decodePlans(buildJsonObject { put("plans", "not-an-array") })
        }
        assertFailsWith<MalformedDocumentsException> { DocumentsDecoder.decodeBriefs(JsonNull) }
        assertFailsWith<MalformedDocumentsException> {
            DocumentsDecoder.decodeBriefs(buildJsonObject {})
        }

        var returnMalformed = true
        val harness =
            Harness(
                this,
                responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" ->
                            FakeHost.result(frame, snapshotWithDocuments(supported = true))
                        "plans" ->
                            FakeHost.result(
                                frame,
                                if (returnMalformed) buildJsonObject {}
                                else
                                    buildJsonObject {
                                        putJsonArray("plans") {
                                            add(
                                                buildJsonObject {
                                                    put("id", "plan-ok")
                                                    put("kind", "plan")
                                                    put("title", "Good plan")
                                                }
                                            )
                                        }
                                        putJsonArray("threads") {}
                                    },
                            )
                        "read_brief" ->
                            FakeHost.result(frame, buildJsonObject { putJsonArray("briefs") {} })
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val docs = DocsStore()
        docs.refresh(harness.store, Fixtures.MAC)
        assertFalse(docs.state(Fixtures.MAC).loaded)
        assertNotNull(docs.state(Fixtures.MAC).error)

        // Once valid data loads, a later malformed response keeps the previous content.
        returnMalformed = false
        docs.refresh(harness.store, Fixtures.MAC)
        assertTrue(docs.state(Fixtures.MAC).loaded)
        assertEquals(listOf("plan-ok"), docs.state(Fixtures.MAC).plans.map { it.id })

        returnMalformed = true
        docs.refresh(harness.store, Fixtures.MAC)
        assertTrue(docs.state(Fixtures.MAC).loaded)
        assertEquals(listOf("plan-ok"), docs.state(Fixtures.MAC).plans.map { it.id })
    }

    @Test
    fun overlappingRefreshesIgnoreStaleOutOfOrderResponse() = runTest {
        var heldFirstPlansFrame: JsonObject? = null
        var callCount = 0
        val harness =
            Harness(
                this,
                responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" ->
                            FakeHost.result(frame, snapshotWithDocuments(supported = true))
                        "plans" -> {
                            val current = ++callCount
                            if (current == 1) {
                                heldFirstPlansFrame = frame
                                null
                            } else {
                                FakeHost.result(
                                    frame,
                                    buildJsonObject {
                                        putJsonArray("plans") {
                                            add(
                                                buildJsonObject {
                                                    put("id", "fresh-plan")
                                                    put("kind", "plan")
                                                    put("title", "Fresh")
                                                    put("revision", 2)
                                                }
                                            )
                                        }
                                        putJsonArray("threads") {}
                                    },
                                )
                            }
                        }
                        "plan" ->
                            FakeHost.result(
                                frame,
                                buildJsonObject {
                                    put("id", "fresh-plan")
                                    put("title", "Fresh")
                                    put("text", "Fresh preview")
                                },
                            )
                        "read_brief" ->
                            FakeHost.result(frame, buildJsonObject { putJsonArray("briefs") {} })
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val docs = DocsStore()
        val slowFirst = async { docs.refresh(harness.store, Fixtures.MAC) }
        runCurrent()
        val firstFrame = checkNotNull(heldFirstPlansFrame)

        // Second refresh starts and completes while the first is still pending on the wire.
        docs.refresh(harness.store, Fixtures.MAC)
        assertEquals(listOf("fresh-plan"), docs.state(Fixtures.MAC).plans.map { it.id })
        val freshCard = DocCard.fromPlan(docs.state(Fixtures.MAC).plans.single())
        docs.loadPreview(harness.store, Fixtures.MAC, DocSegment.Plans, freshCard)
        assertNotNull(docs.state(Fixtures.MAC).preview(DocSegment.Plans, freshCard.version))

        // Deliver the stale first reply late: it must not overwrite the newer list or evict its
        // preview.
        harness.socket.deliver(
            FakeHost.result(
                firstFrame,
                buildJsonObject {
                    putJsonArray("plans") {
                        add(
                            buildJsonObject {
                                put("id", "stale-plan")
                                put("kind", "plan")
                                put("title", "Stale")
                                put("revision", 1)
                            }
                        )
                    }
                    putJsonArray("threads") {}
                },
            )
        )
        slowFirst.await()
        assertEquals(listOf("fresh-plan"), docs.state(Fixtures.MAC).plans.map { it.id })
        assertNotNull(docs.state(Fixtures.MAC).preview(DocSegment.Plans, freshCard.version))
    }
}
