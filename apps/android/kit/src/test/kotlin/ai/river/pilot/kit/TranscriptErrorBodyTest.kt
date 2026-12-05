package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

class TranscriptErrorBodyTest {
    private val thread = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val item =
        Item(
            "failure",
            seq = 12,
            threadId = thread.thread,
            kind = ItemKind.Error,
            text = "An error occurred.",
            state = ItemState.Complete,
        )
    private val preview = item.copy(text = item.text.take(4), textBytes = item.text.length.toLong())

    @Test
    fun currentMacReturnsTheEntireDiagnosticAcrossChunks() = runTest {
        val host = FoldedHost(texts = mutableMapOf(item.id to item.text), chunk = 5)
        val harness = Harness(this, responder = host)
        harness.connect(this)
        assertEquals(item.text, harness.store.fullText(thread, preview))
        assertEquals(
            listOf("0", "5", "10", "15"),
            harness.socket.calls("body").map {
                it.getValue("args").jsonObject.getValue("offset").jsonPrimitive.content
            },
        )
    }

    @Test
    fun locallyClippedErrorsUseOneExactPageOnAnOlderMac() = runTest {
        var row = item
        val legacy = FakeHost.responder()
        val harness =
            Harness(
                this,
                responder = { frame ->
                    if (frame.getValue("call").jsonPrimitive.content != "transcript_page")
                        legacy(frame)
                    else
                        FakeHost.result(
                            frame,
                            buildJsonObject {
                                put("threadId", thread.thread)
                                put("items", JsonArray(listOf(RiverPilotJson.encodeToJsonElement(row))))
                            },
                        )
                },
            )
        harness.connect(this)
        assertEquals(item.text, harness.store.fullText(thread, preview))
        val args = harness.socket.calls("transcript_page").single().getValue("args").jsonObject
        assertEquals("13", args.getValue("before").jsonPrimitive.content)
        row = preview
        assertFailsWith<IllegalArgumentException> { harness.store.fullText(thread, preview) }
        assertEquals(2, harness.socket.calls("transcript_page").size)
        assertTrue(harness.socket.calls("body").isEmpty())
    }
}
