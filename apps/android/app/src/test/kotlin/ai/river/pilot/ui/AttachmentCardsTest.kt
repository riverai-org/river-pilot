package ai.river.pilot.ui

import ai.river.pilot.kit.AnswerLink
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostInfo
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.RelayTransport
import ai.river.pilot.kit.RelayUpdate
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.toJson
import android.app.Application
import android.graphics.Bitmap
import android.graphics.Color
import androidx.activity.ComponentDialog
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.height
import androidx.compose.ui.unit.width
import java.io.ByteArrayOutputStream
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class AttachmentCardsTest {
    @get:Rule val compose = createComposeRule()

    @After
    fun tearDown() {
        clearPictureCache()
    }

    private fun samplePngBytes(): ByteArray {
        val bmp = Bitmap.createBitmap(160, 120, Bitmap.Config.ARGB_8888)
        bmp.eraseColor(Color.rgb(24, 64, 128))
        val out = ByteArrayOutputStream()
        bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
        return out.toByteArray()
    }

    @Test
    fun metadataOnlyPdfAppearsOncePerMessageIncludingLinkedReplies() {
        val pdf = Attachment("/fixture/Report.pdf", "Report.pdf", "application/pdf")
        val reply =
            Item(
                "a",
                threadId = "t",
                kind = ItemKind.Assistant,
                text = "Here is the report.",
                state = ItemState.Complete,
                attachments = listOf(pdf),
            )
        val user = reply.copy(id = "u", kind = ItemKind.User, text = "Please review this file.")
        val linked = reply.copy(id = "b", answers = user.id)
        compose.setContent {
            RiverPilotTheme {
                androidx.compose.foundation.layout.Column {
                    for (message in listOf(user, reply, linked)) {
                        val place =
                            if (message == linked)
                                TurnPlace(answer = AnswerLink(linked, user, true))
                            else TurnPlace()
                        TextMessage(message, null, place, false, null, {}, {}, {})
                    }
                }
            }
        }
        compose.onAllNodesWithTag("attachment-card").assertCountEquals(3)
        compose.onAllNodesWithText(pdf.name, useUnmergedTree = true).assertCountEquals(3)
        val replyFile = compose.onAllNodesWithTag("attachment-card")[1].getUnclippedBoundsInRoot()
        assertTrue(
            replyFile.top >= compose.onNodeWithTag("assistant-a").getUnclippedBoundsInRoot().bottom
        )
        compose
            .onNode(hasTestTag("attachment-card") and hasAnyAncestor(hasTestTag("answer-card-b")))
            .assertExists()
    }

    @Test
    fun fileOnlyUserMessageShowsOneTileAndNoDuplicateTag() {
        val pdf = Attachment("/fixture/Report.pdf", "Report.pdf", "application/pdf")
        compose.setContent { RiverPilotTheme { UserBubble("", attachments = listOf(pdf, pdf)) } }
        compose.onNodeWithTag("attachment-card").assertIsDisplayed()
        compose.onAllNodesWithText(pdf.name, useUnmergedTree = true).assertCountEquals(1)
        assertEquals(
            0f,
            compose.onNodeWithTag("attachments").getUnclippedBoundsInRoot().top.value,
            1f,
        )
    }

    @Test
    fun attachmentTilesKeepDesktopLabelsAndDoNotReplaceProse() {
        val files =
            listOf(
                Attachment("/att/p.png", "original.png", "image/png"),
                Attachment("/att/memo.md", "memo.md", "text/markdown"),
                Attachment("/att/memo", "notes", "text/plain"),
            )
        compose.setContent {
            RiverPilotTheme {
                UserBubble(
                    "See [the memo](</att/memo.md>).\n\n[Image 1](</att/p.png>)",
                    attachments = files,
                )
            }
        }
        compose.onNodeWithText("See the memo.").assertIsDisplayed()
        compose.onAllNodesWithTag("attachment-card").assertCountEquals(3)
        compose.onAllNodesWithText("Image 1", useUnmergedTree = true).assertCountEquals(1)
        compose.onAllNodesWithText("notes", useUnmergedTree = true).assertCountEquals(1)
        compose.onNodeWithText("original.png").assertDoesNotExist()
    }

    @Test
    fun receivedInlineImageUsesTheThreadFolderWithoutHidingSameNamedFilesElsewhere() {
        val scope = MainScope()
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { error("offline") },
                Dispatchers.Default.limitedParallelism(1),
            )
        val store = ThreadStore(relay, scope, Dispatchers.Main.immediate)
        val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo/docs"))
        val chart = Attachment("/repo/chart.png", "chart.png", "image/png")
        val other = chart.copy(path = "/other/chart.png")
        val inline = chart.copy(path = ".././chart.png")
        listOf(chart, other, inline).forEach { primePickedAttachment("mac", it, samplePngBytes()) }
        try {
            val row =
                Item(
                    "a",
                    threadId = "t",
                    kind = ItemKind.Assistant,
                    text = "> - ![Inline](.././chart.png)",
                    state = ItemState.Complete,
                    attachments = listOf(chart, other),
                )
            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        TextMessage(row, null, TurnPlace(), false, null, {}, {}, {})
                    }
                }
            }
            compose.onAllNodesWithTag("picture").assertCountEquals(2)
            compose.onNodeWithContentDescription("Inline").assertIsDisplayed()
            compose.onNodeWithContentDescription("chart.png").assertIsDisplayed()
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun sentAttachmentsRenderBelowChatBubbleWithPureImageAnd128x120FileCards() {
        val img = Attachment("/att/shot.png", "Image 1", "image/png")
        val md = Attachment("/att/hello.md", "hello.md", "text/markdown")
        val csv = Attachment("/att/metrics.csv", "metrics.csv", "text/csv")
        val zip = Attachment("/att/bundle.zip", "bundle.zip", "application/zip")

        primePickedAttachment("mac", img, samplePngBytes())
        primePickedAttachment("mac", md, "# Summary\n\n- Mobile cards".encodeToByteArray())
        primePickedAttachment("mac", csv, "Service,RPS\ngateway,1420\n".encodeToByteArray())
        primePickedAttachment("mac", zip, byteArrayOf(0x50, 0x4B, 0x03, 0x04, 0x00))

        val scope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main.immediate
            )
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { error("offline") },
                kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1),
            )
        val store =
            ai.river.pilot.kit.ThreadStore(relay, scope, kotlinx.coroutines.Dispatchers.Default)
        val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo"))
        try {

            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        UserBubble(
                            text = "Here are the project files:",
                            attachments = listOf(img, md, csv, zip),
                        )
                    }
                }
            }
            compose.waitForIdle()

            val bubbleBounds =
                compose.onNodeWithText("Here are the project files:").getUnclippedBoundsInRoot()
            val attachmentsBounds = compose.onNodeWithTag("attachments").getUnclippedBoundsInRoot()
            assertTrue(
                "attachments (${attachmentsBounds.top}) must sit below bubble (${bubbleBounds.bottom})",
                attachmentsBounds.top >= bubbleBounds.bottom,
            )

            // Sent image is pure 120dp-high preview with no filename footer text.
            val pictureBounds =
                compose.onNodeWithTag("picture").assertIsDisplayed().getUnclippedBoundsInRoot()
            assertEquals(120f, pictureBounds.height.value, 1f)
            compose.onAllNodesWithTag("attachment-card").assertCountEquals(3)

            val cardBounds =
                compose.onAllNodesWithTag("attachment-card")[0].getUnclippedBoundsInRoot()
            assertEquals(128f, cardBounds.width.value, 1f)
            assertEquals(120f, cardBounds.height.value, 1f)

            compose.onNodeWithText("hello.md").assertIsDisplayed()
            compose.onNodeWithText("MD").assertIsDisplayed()
            compose.onNodeWithText("metrics.csv").assertIsDisplayed()
            compose.onNodeWithText("CSV").assertIsDisplayed()
            compose.onNodeWithText("bundle.zip").assertIsDisplayed()
            compose.onAllNodesWithText("ZIP").onFirst().assertIsDisplayed()
        } finally {
            scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
        }
    }

    @Test
    fun composerAttachmentsRender56dpCompactTilesAndInvokeRemove() {
        val md = Attachment("/att/hello.md", "hello.md", "text/markdown")
        primePickedAttachment("mac", md, "# Draft".encodeToByteArray())
        val removed = mutableListOf<Attachment>()

        compose.setContent {
            RiverPilotTheme {
                AttachmentsRow(attachments = listOf(md), onRemove = { removed += it })
            }
        }
        compose.waitForIdle()

        val cardBounds =
            compose.onNodeWithTag("attachment-card").assertIsDisplayed().getUnclippedBoundsInRoot()
        assertEquals(116f, cardBounds.width.value, 1f)
        assertEquals(56f, cardBounds.height.value, 1f)

        compose.onNodeWithTag("remove-attachment").performClick()
        assertEquals(listOf(md), removed)
    }

    @Test
    fun fileSheetScrollsUnderTheFixedHeaderAtDoubleTextSize() {
        val file =
            Attachment("/att/notes.txt", "Mobile release planning meeting notes.txt", "text/plain")
        val text = (1..100).joinToString("\n") { "Line $it" }
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, 2f)
            ) {
                RiverPilotTheme {
                    AttachmentPreviewSheet(file, ShownFilePreview.Text(text, null), false, null) {}
                }
            }
        }
        val sheet = compose.onNodeWithTag("attachment-preview-sheet").getUnclippedBoundsInRoot()
        assertTrue(sheet.height > 650.dp)
        val heading = SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading)
        val title = compose.onNode(hasText(file.name) and heading)
        val header = title.assertIsDisplayed().getUnclippedBoundsInRoot()
        val close = compose.onNodeWithText("Close").getUnclippedBoundsInRoot()
        assertTrue(close.height >= 48.dp)
        assertTrue(close.right <= header.left || close.bottom <= header.top)
        val document = compose.onNodeWithText(text)
        assertTrue(document.getUnclippedBoundsInRoot().width >= sheet.width - 32.dp)
        document.performTouchInput { swipeUp() }
        compose.waitForIdle()
        val range =
            document.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange]
        assertTrue(range.value() > 0f)
        assertEquals(header, title.getUnclippedBoundsInRoot())
    }

    @Test
    fun backCancelsTheFileReadAndReopeningRetriesThenRevalidatesTheCachedPreview() {
        val cancelled = CompletableDeferred<Unit>()
        val reads = mutableListOf<JsonObject>()
        val relay =
            object : RelayTransport {
                override val url = "fixture"
                override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
                override val hostConnections = MutableStateFlow(emptyMap<String, ConnectionState>())
                override val openUpdate = RelayUpdate.State(ConnectionState.Open)

                override suspend fun start() {
                    updates.send(openUpdate)
                    updates.send(RelayUpdate.Hosts(listOf(HostInfo("mac", "Mac", 1, "1"))))
                }

                override suspend fun close() {
                    updates.close()
                }

                override suspend fun networkSwitched() = false

                override suspend fun reconnectNow(fresh: Boolean) = false

                override suspend fun call(
                    host: String,
                    name: String,
                    args: JsonElement,
                ): JsonElement {
                    if (name == "snapshot") {
                        return Snapshot(
                                emptyList(),
                                emptyList(),
                                emptyList(),
                                emptyMap(),
                                capabilities = Capabilities(attachmentPreviews = true),
                            )
                            .toJson()
                    }
                    if (name != "read_attachment_preview") return JsonObject(emptyMap())
                    reads += args.jsonObject
                    return when (reads.size) {
                        1 -> JsonObject(emptyMap()) // No automatic thumbnail.
                        2 ->
                            try {
                                awaitCancellation()
                            } finally {
                                cancelled.complete(Unit)
                            }
                        3 -> throw IOException("Preview unavailable")
                        4 ->
                            buildJsonObject {
                                put("kind", "text")
                                put("text", "Recovered notes")
                                put("etag", "v1")
                            }
                        else -> buildJsonObject { put("unchanged", true) }
                    }
                }
            }
        val scope = MainScope()
        val store = ThreadStore(relay, scope, Dispatchers.Main.immediate)
        val file = Attachment("/att/notes.txt", "notes.txt", "text/plain")
        try {
            compose.runOnUiThread { store.start() }
            compose.setContent {
                RiverPilotTheme {
                    val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo"))
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        val reply =
                            Item(
                                "a",
                                threadId = "t",
                                kind = ItemKind.Assistant,
                                text = "",
                                state = ItemState.Complete,
                                attachments = listOf(file),
                            )
                        TextMessage(reply, null, TurnPlace(), false, null, {}, {}, {})
                    }
                }
            }
            val tile = compose.onNodeWithTag("attachment-card")
            val sheet = hasTestTag("attachment-preview-sheet")
            tile.performClick()
            val progress = SemanticsMatcher.keyIsDefined(SemanticsProperties.ProgressBarRangeInfo)
            compose.onNode(hasAnyAncestor(sheet) and progress).assertIsDisplayed()
            compose.runOnIdle {
                (ShadowDialog.getLatestDialog() as ComponentDialog)
                    .onBackPressedDispatcher
                    .onBackPressed()
            }
            compose.onNode(sheet).assertDoesNotExist()
            assertTrue(cancelled.isCompleted)

            tile.performClick()
            compose.onNodeWithText("Preview unavailable").assertIsDisplayed()
            compose.onNodeWithText("Close").performClick()
            val body = compose.onNode(hasAnyAncestor(sheet) and hasText("Recovered notes"))
            tile.performClick()
            body.assertIsDisplayed()
            compose.onNodeWithText("Close").performClick()
            body.assertDoesNotExist()
            tile.performClick()
            body.assertIsDisplayed()
            assertEquals(5, reads.size)
            assertEquals("v1", reads.last().getValue("known").jsonPrimitive.content)
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun attachmentsLoadLightweightPreviewsOnMountAndDownloadFullFilesOnlyWhenPressed() {
        val frames =
            kotlinx.coroutines.channels.Channel<String>(
                kotlinx.coroutines.channels.Channel.UNLIMITED
            )
        val fullImageCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val previewCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val sliceCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val pngBase64 = java.util.Base64.getEncoder().encodeToString(samplePngBytes())
        val socket =
            object : ai.river.pilot.kit.WebSocketConnection {
                override suspend fun send(text: String) {
                    val frame = ai.river.pilot.kit.RiverPilotJson.parseToJsonElement(text)
                    val obj = frame as? kotlinx.serialization.json.JsonObject ?: return
                    val id = obj["id"] ?: return
                    val call =
                        (obj["call"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                            ?: return
                    val args = obj["args"] as? kotlinx.serialization.json.JsonObject
                    val path =
                        (args?.get("path") as? kotlinx.serialization.json.JsonPrimitive)
                            ?.content
                            .orEmpty()
                    when (call) {
                        "snapshot" -> {
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"mac","result":{"threads":[],"items":[],"queued":[],"alerts":{},"capabilities":{"attachmentPreviews":true,"mediaSlices":true}}}"""
                            )
                        }
                        "read_image" -> {
                            fullImageCalls.incrementAndGet()
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"mac","result":{"path":"$path","url":"data:image/png;base64,$pngBase64"}}"""
                            )
                        }
                        "read_attachment_preview" -> {
                            previewCalls.incrementAndGet()
                            val reply =
                                when {
                                    path.endsWith(".md") ->
                                        """{"kind":"text","path":"$path","text":"# Lightweight Preview\nBody","etag":"e-md"}"""
                                    else ->
                                        """{"kind":"image","path":"$path","url":"data:image/png;base64,$pngBase64","size":2048,"etag":"e-img"}"""
                                }
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"mac","result":$reply}"""
                            )
                        }
                        "read_media_slice" -> {
                            sliceCalls.incrementAndGet()
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"mac","result":{"path":"$path","mediaType":"video/mp4","totalBytes":16,"offset":0,"bytesBase64":"AAAAFGZ0eXBpc29t","eof":true}}"""
                            )
                        }
                    }
                }

                override suspend fun receive(): String = frames.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    frames.close()
                }
            }

        val scope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main.immediate
            )
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { socket },
                kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1),
            )
        val store =
            ai.river.pilot.kit.ThreadStore(relay, scope, kotlinx.coroutines.Dispatchers.Default)
        val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo"))
        val remoteImg = Attachment("/att/remote.png", "remote.png", "image/png")
        val md = Attachment("/att/upgrade.md", "upgrade.md", "text/markdown")
        val vid = Attachment("/att/clip.mp4", "clip.mp4", "video/mp4")

        try {
            compose.runOnUiThread { store.start() }
            frames.trySend(
                """{"type":"hosts","hosts":[{"id":"mac","name":"Mac","protocol":1,"version":"1.0"}]}"""
            )
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                store.host("mac")?.snapshot != null
            }

            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        UserBubble(
                            text = "Remote attachments:",
                            attachments = listOf(remoteImg, md, vid),
                        )
                    }
                }
            }

            // 1. All 3 cards fetch lightweight previews (`read_attachment_preview`), with ZERO
            //    full-file `read_image` or `read_media_slice` downloads!
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                previewCalls.get() == 3
            }
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                // The image decoder can finish after the Markdown preview is already visible.
                runCatching {
                        compose.onNodeWithText("Lightweight Preview").assertIsDisplayed()
                        compose.onNodeWithTag("picture").assertIsDisplayed()
                        compose.onNodeWithTag("sent-video").assertIsDisplayed()
                    }
                    .isSuccess
            }
            assertEquals(0, fullImageCalls.get())
            assertEquals(0, sliceCalls.get())

            // 2. Pressing the image preview fetches full-resolution `read_image` on demand.
            compose.onNodeWithTag("picture").performClick()
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                fullImageCalls.get() == 1
            }
            compose.onNodeWithContentDescription("Close image preview").performClick()
            compose.waitForIdle()

            // 3. Pressing the video poster fetches `read_media_slice` on demand.
            compose.onNodeWithTag("sent-video").performClick()
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                sliceCalls.get() >= 1
            }
        } finally {
            scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
        }
    }

    @Test
    fun sentAndComposerVideoAttachmentsRenderPure120dpAnd56dpPosterPreviewsWithDuration() {
        val video = Attachment("/att/demo.mp4", "demo.mp4", "video/mp4")
        val poster =
            android.graphics.Bitmap.createBitmap(320, 180, android.graphics.Bitmap.Config.ARGB_8888)
        primeVideoPreview(
            host = "mac",
            attachment = video,
            posterBitmap = poster,
            durationMs = 14_200L,
            width = 1920,
            height = 1080,
            size = 20L,
        )

        val scope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main.immediate
            )
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { throw AssertionError("unexpected connect") },
                kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1),
            )
        val store =
            ai.river.pilot.kit.ThreadStore(relay, scope, kotlinx.coroutines.Dispatchers.Default)
        val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo"))

        try {
            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        androidx.compose.foundation.layout.Column {
                            UserBubble(text = "Check this clip:", attachments = listOf(video))
                            AttachmentsRow(attachments = listOf(video), onRemove = {})
                        }
                    }
                }
            }
            compose.waitForIdle()

            val sentBounds =
                compose.onNodeWithTag("sent-video").assertIsDisplayed().getUnclippedBoundsInRoot()
            assertEquals(120f, sentBounds.height.value, 1f)

            val composerBounds =
                compose
                    .onNodeWithTag("composer-video")
                    .assertIsDisplayed()
                    .getUnclippedBoundsInRoot()
            assertEquals(56f, composerBounds.width.value, 1f)
            assertEquals(56f, composerBounds.height.value, 1f)

            compose.onAllNodesWithText("0:14").onFirst().assertIsDisplayed()
        } finally {
            scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
        }
    }

    // Save uses the MIME type reported by Android's image decoder, not the host's filename.
    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun imagesRemainOpenableViaReadImageOnHostsWithoutPreviewCapability() {
        val frames =
            kotlinx.coroutines.channels.Channel<String>(
                kotlinx.coroutines.channels.Channel.UNLIMITED
            )
        val fullImageCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val previewCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val pendingImage = java.util.concurrent.atomic.AtomicReference<String>()
        val pngBase64 = java.util.Base64.getEncoder().encodeToString(samplePngBytes())
        val socket =
            object : ai.river.pilot.kit.WebSocketConnection {
                override suspend fun send(text: String) {
                    val obj =
                        ai.river.pilot.kit.RiverPilotJson.parseToJsonElement(text)
                            as? kotlinx.serialization.json.JsonObject ?: return
                    val id = obj["id"] ?: return
                    val call =
                        (obj["call"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                            ?: return
                    when (call) {
                        "snapshot" ->
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"old-mac","result":{"threads":[],"items":[],"queued":[],"alerts":{},"capabilities":{}}}"""
                            )
                        "read_image" -> {
                            fullImageCalls.incrementAndGet()
                            pendingImage.set(
                                """{"type":"result","id":$id,"host":"old-mac","result":{"path":"/att/legacy.png","url":"data:image/png;base64,$pngBase64"}}"""
                            )
                        }
                        "read_attachment_preview" -> previewCalls.incrementAndGet()
                    }
                }

                override suspend fun receive(): String = frames.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    frames.close()
                }
            }

        val scope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main.immediate
            )
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { socket },
                kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1),
            )
        val store =
            ai.river.pilot.kit.ThreadStore(relay, scope, kotlinx.coroutines.Dispatchers.Default)
        val links = MarkdownLinks(pictures = PictureSource(store, "old-mac", "/repo"))
        val legacyImg = Attachment("/att/legacy.png", "legacy.png", "image/png")

        try {
            compose.runOnUiThread { store.start() }
            frames.trySend(
                """{"type":"hosts","hosts":[{"id":"old-mac","name":"Old Mac","protocol":1,"version":"1.0"}]}"""
            )
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                store.host("old-mac")?.snapshot != null
            }

            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        UserBubble(text = "From older host:", attachments = listOf(legacyImg))
                    }
                }
            }
            compose.waitForIdle()
            org.robolectric.shadows.ShadowLooper.idleMainLooper()

            // Mount performs zero downloads on older hosts and renders a tappable fallback card.
            assertEquals(0, fullImageCalls.get())
            assertEquals(0, previewCalls.get())
            compose.onNodeWithTag("attachment-card").assertIsDisplayed().performClick()

            // Hold the response until the loading dialog is visible. Closing it before decoding
            // completes would cancel thumbnail promotion.
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                pendingImage.get() != null
            }
            compose.onNodeWithTag("picture-whole").assertIsDisplayed()
            compose.onNodeWithContentDescription("Save image").assertDoesNotExist()
            compose.onNodeWithTag("picture").assertDoesNotExist()
            frames.trySend(checkNotNull(pendingImage.get())).getOrThrow()
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                runCatching {
                        compose
                            .onNodeWithTag("picture-whole")
                            .assertIsDisplayed()
                            .assertContentDescriptionEquals(legacyImg.name)
                    }
                    .isSuccess
            }
            assertEquals(1, fullImageCalls.get())
            compose.onNodeWithContentDescription("Save image").assertIsDisplayed()
            compose.onNodeWithContentDescription("Close image preview").performClick()
            compose.waitForIdle()
            compose.onNodeWithTag("picture").assertIsDisplayed()
        } finally {
            scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
        }
    }

    @Test
    fun cancelingMultiSliceVideoDownloadDeletesPartialTempFile() {
        val frames =
            kotlinx.coroutines.channels.Channel<String>(
                kotlinx.coroutines.channels.Channel.UNLIMITED
            )
        val sliceCalls = java.util.concurrent.atomic.AtomicInteger(0)
        val socket =
            object : ai.river.pilot.kit.WebSocketConnection {
                override suspend fun send(text: String) {
                    val obj =
                        ai.river.pilot.kit.RiverPilotJson.parseToJsonElement(text)
                            as? kotlinx.serialization.json.JsonObject ?: return
                    val id = obj["id"] ?: return
                    val call =
                        (obj["call"] as? kotlinx.serialization.json.JsonPrimitive)?.content
                            ?: return
                    when (call) {
                        "snapshot" ->
                            frames.trySend(
                                """{"type":"result","id":$id,"host":"mac","result":{"threads":[],"items":[],"queued":[],"alerts":{},"capabilities":{"mediaSlices":true}}}"""
                            )
                        "read_media_slice" -> {
                            if (sliceCalls.incrementAndGet() == 1) {
                                // First slice succeeds (`eof = false`); second slice hangs until
                                // the download coroutine is canceled.
                                frames.trySend(
                                    """{"type":"result","id":$id,"host":"mac","result":{"path":"/att/big.mp4","mediaType":"video/mp4","totalBytes":2048,"offset":0,"bytesBase64":"AAAAFGZ0eXBpc29t","eof":false}}"""
                                )
                            }
                        }
                    }
                }

                override suspend fun receive(): String = frames.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    frames.close()
                }
            }

        val scope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + kotlinx.coroutines.Dispatchers.Main.immediate
            )
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://pic.invalid/client",
                { socket },
                kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1),
            )
        val store =
            ai.river.pilot.kit.ThreadStore(relay, scope, kotlinx.coroutines.Dispatchers.Default)
        val cacheRoot = java.nio.file.Files.createTempDirectory("rp-cancel-vid-").toFile()
        try {
            store.start()
            frames.trySend(
                """{"type":"hosts","hosts":[{"id":"mac","name":"Mac","protocol":1,"version":"1.0"}]}"""
            )
            compose.waitUntil(5_000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                store.host("mac")?.snapshot != null
            }

            val downloadJob =
                kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.Dispatchers.IO).launch {
                    store.downloadVideoToCache("mac", "/att/big.mp4", "/repo", cacheRoot)
                }
            try {
                compose.waitUntil(5_000) { sliceCalls.get() >= 2 }
                kotlinx.coroutines.runBlocking {
                    kotlinx.coroutines.withTimeout(10_000) { downloadJob.cancelAndJoin() }
                }
            } finally {
                downloadJob.cancel()
            }

            val mediaDir = java.io.File(cacheRoot, "river-pilot-media")
            val leftovers = mediaDir.listFiles().orEmpty().filter { it.name.endsWith(".part") }
            assertEquals(
                "canceled download must delete partial .part files",
                emptyList<java.io.File>(),
                leftovers,
            )

            // Also cover cancellation during the `FileOutputStream(part)` worker acquisition step
            // right after the file handle opens on `work`, before `withContext(work)` resumes the
            // caller coroutine. Sharing one single-threaded dispatcher between `raceJob` and
            // `gatingWork` (while keeping `gatingWork` a distinct CoroutineDispatcher so
            // `withContext(work)` still dispatches) serializes `block.run()` and resumption so
            // cancellation deterministically runs before `readMediaSlice`.
            val slicesBeforeRace = sliceCalls.get()
            val raceDispatcher = kotlinx.coroutines.Dispatchers.Default.limitedParallelism(1)
            val cancelTarget =
                java.util.concurrent.atomic.AtomicReference<kotlinx.coroutines.Job?>(null)
            val workBlocks = java.util.concurrent.atomic.AtomicInteger(0)
            val gatingWork =
                object : kotlinx.coroutines.CoroutineDispatcher() {
                    override fun dispatch(
                        context: kotlin.coroutines.CoroutineContext,
                        block: Runnable,
                    ) {
                        raceDispatcher.dispatch(
                            context,
                            Runnable {
                                val step = workBlocks.incrementAndGet()
                                block.run()
                                // Step 1 = mkdirs(), step 2 = dest.exists(), step 3 =
                                // FileOutputStream(part)
                                if (step == 3) {
                                    cancelTarget.get()?.cancel()
                                }
                            },
                        )
                    }
                }
            val raceStore = ai.river.pilot.kit.ThreadStore(relay, scope, gatingWork)
            val raceCacheRoot = java.nio.file.Files.createTempDirectory("rp-race-vid-").toFile()
            val raceJob =
                kotlinx.coroutines.CoroutineScope(raceDispatcher).launch(
                    start = kotlinx.coroutines.CoroutineStart.LAZY
                ) {
                    raceStore.downloadVideoToCache("mac", "/att/race.mp4", "/repo", raceCacheRoot)
                }
            try {
                // Publish the Job handle before starting so step 3 can never observe null and
                // leave `raceJob` suspended forever on an unanswered `read_media_slice` RPC.
                cancelTarget.set(raceJob)
                raceJob.start()
                kotlinx.coroutines.runBlocking {
                    kotlinx.coroutines.withTimeout(10_000) { raceJob.join() }
                }
                assertTrue("acquisition-race job must have been canceled", raceJob.isCancelled)
                assertEquals(
                    "acquisition-race cancellation must occur before read_media_slice",
                    slicesBeforeRace,
                    sliceCalls.get(),
                )
                assertTrue(
                    "acquisition-race must run open (step 3) and cleanup (step 4)",
                    workBlocks.get() >= 4,
                )

                val raceMediaDir = java.io.File(raceCacheRoot, "river-pilot-media")
                val raceLeftovers =
                    raceMediaDir.listFiles().orEmpty().filter { it.name.endsWith(".part") }
                assertEquals(
                    "acquisition-race cancellation must close stream and delete .part file",
                    emptyList<java.io.File>(),
                    raceLeftovers,
                )
            } finally {
                raceJob.cancel()
                raceCacheRoot.deleteRecursively()
            }
        } finally {
            cacheRoot.deleteRecursively()
            scope.coroutineContext[kotlinx.coroutines.Job]?.cancel()
        }
    }
}
