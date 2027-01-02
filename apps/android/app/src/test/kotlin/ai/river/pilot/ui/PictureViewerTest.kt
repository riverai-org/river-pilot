package ai.river.pilot.ui

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.HostImage
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.ThreadStore
import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.graphics.Bitmap
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.unit.IntSize
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModelProvider
import java.io.ByteArrayOutputStream
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class PictureViewerTest {
    @get:Rule val compose = createComposeRule()
    @get:Rule val temp = TemporaryFolder()

    // Two 4×4 frames (red, then blue), each held for 100 ms, looping indefinitely.
    private val gif =
        HostImage(
            "image/gif",
            java.util.Base64.getDecoder()
                .decode(
                    "R0lGODlhBAAEAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQACgAAACwAAAAABAAEAAAICQABCBxIsCCAgAAh+QQBCgABACwAAAAABAAEAIEAAP8AAAAAAAAAAAAICQABCBxIsCCAgAA7"
                ),
        )

    @Test
    fun gifPlaysInChatAndInTheViewerWithoutLeavingTwoPlayersRunning() {
        val attachment = Attachment("/att/motion.gif", "motion.gif", gif.mediaType)
        val scope = MainScope()
        val relay =
            RelayClient(
                "wss://pic.invalid/client",
                { error("offline") },
                Dispatchers.Default.limitedParallelism(1),
            )
        val store = ThreadStore(relay, scope, Dispatchers.Default)
        val source = PictureSource(store, "mac", "/repo")
        primePickedAttachment("mac", attachment, gif.bytes)
        lateinit var chat: android.view.View
        fun findPlayer(view: android.view.View): android.graphics.drawable.AnimatedImageDrawable? {
            if (view is android.widget.ImageView)
                return view.drawable as? android.graphics.drawable.AnimatedImageDrawable
            if (view is android.view.ViewGroup) {
                for (index in 0 until view.childCount) findPlayer(view.getChildAt(index))?.let {
                    return it
                }
            }
            return null
        }
        fun playing(root: android.view.View): android.graphics.drawable.AnimatedImageDrawable {
            compose.waitUntil(5000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                findPlayer(root)?.isRunning == true
            }
            return checkNotNull(findPlayer(root))
        }
        try {
            compose.setContent {
                RiverPilotTheme {
                    chat = LocalView.current.rootView
                    HostPicture(source, attachment.path, "Motion")
                }
            }
            val inline = playing(chat)
            compose.onNodeWithTag("picture").performClick()
            compose.onNodeWithTag("picture-whole").assertIsDisplayed()
            val dialog = org.robolectric.shadows.ShadowDialog.getLatestDialog()
            val player = playing(checkNotNull(dialog.window).decorView)
            assertFalse(inline.isRunning)
            compose
                .onNodeWithTag("picture-whole")
                .performTouchInput { doubleClick(center) }
                .assert(hasStateDescription("250%"))
            compose.onNodeWithContentDescription("Close image preview").performClick()
            compose.onNodeWithTag("picture-whole").assertDoesNotExist()
            assertFalse(player.isRunning)
            playing(chat)
        } finally {
            scope.cancel()
            clearPictureCache()
        }
    }

    @Test
    fun animatedGifKeepsItsPlaybackAndOriginalBytes() {
        val animation = requireNotNull(decodeAnimation(gif, 4, 4))
        assertEquals(4, animation.intrinsicWidth)
        assertEquals(
            android.graphics.drawable.AnimatedImageDrawable.REPEAT_INFINITE,
            animation.repeatCount,
        )
        assertEquals("motion.gif", pictureName("motion.gif", gif.mediaType))
        assertTrue(supportsAnimation(gif.mediaType))
        assertFalse(supportsAnimation("image/png"))
    }

    @Test
    fun zoomFollowsFocusAndClampsPanToTheFittedImage() {
        val view = IntSize(400, 800)
        val image = IntSize(1600, 800)
        val focus = Offset(100f, 400f)
        val zoomed = PictureTransform().change(view, image, focus, Offset.Zero, 2.5f)
        assertEquals(Offset(150f, 0f), zoomed.offset)
        val moved = zoomed.change(view, image, focus, Offset(-4000f, 600f), 1f)
        assertEquals(Offset(-300f, 0f), moved.offset)
        val limit = moved.change(view, image, focus, Offset.Zero, 5f)
        assertEquals(6f, limit.scale)
        assertEquals(PictureTransform(), limit.change(view, image, focus, Offset.Zero, .05f))
    }

    @Test
    fun doubleTapZoomsAndResetsAndSingleTapHidesControls() {
        val bitmap = Bitmap.createBitmap(80, 60, Bitmap.Config.ARGB_8888)
        compose.setContent {
            RiverPilotTheme { PictureViewer(bitmap, "Chart", "chart.png", null) {} }
        }
        val picture = compose.onNodeWithTag("picture-whole")
        compose.onNodeWithContentDescription("Save image").assertDoesNotExist()
        picture
            .performTouchInput { doubleClick(center) }
            .assertContentDescriptionEquals("Chart")
            .assert(hasStateDescription("250%"))
        picture.performTouchInput { swipeLeft() }.assert(hasStateDescription("250%"))
        picture.performTouchInput { doubleClick(center) }.assert(hasStateDescription("100%"))
        picture.performTouchInput {
            pinch(
                center - Offset(30f, 0f),
                center + Offset(30f, 0f),
                center - Offset(120f, 0f),
                center + Offset(120f, 0f),
            )
        }
        picture.assert(!hasStateDescription("100%"))
        picture.performTouchInput { click() }
        compose.mainClock.advanceTimeBy(500)
        compose.onNodeWithContentDescription("Close image preview").assertDoesNotExist()
        picture.performTouchInput { click() }
        compose.mainClock.advanceTimeBy(500)
        compose.onNodeWithContentDescription("Close image preview").assertIsDisplayed()
    }

    /**
     * The viewer over a message whose own text can be selected, as a tap on its picture opens it.
     */
    private fun withPictureOpenedFromAMessage(check: () -> Unit) {
        val attachment = Attachment("/repo/chart.png", "chart.png", "image/png")
        val bytes =
            ByteArrayOutputStream()
                .also {
                    Bitmap.createBitmap(160, 120, Bitmap.Config.ARGB_8888)
                        .compress(Bitmap.CompressFormat.PNG, 100, it)
                }
                .toByteArray()
        val scope = MainScope()
        val relay =
            RelayClient(
                "wss://pic.invalid/client",
                { error("offline") },
                Dispatchers.Default.limitedParallelism(1),
            )
        val store = ThreadStore(relay, scope, Dispatchers.Default)
        val links = MarkdownLinks(pictures = PictureSource(store, "mac", "/repo"))
        val message =
            Item(
                "reply",
                threadId = "thread",
                kind = ItemKind.Assistant,
                text = "Here it is.\n\n![Chart](${attachment.path})",
                state = ItemState.Complete,
            )
        primePickedAttachment("mac", attachment, bytes)
        try {
            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalMarkdownLinks provides links) {
                        TextMessage(message, null, TurnPlace(), false, null, {}, {}, {})
                    }
                }
            }
            compose.onNodeWithTag("picture").performClick()
            check()
        } finally {
            scope.cancel()
            clearPictureCache()
        }
    }

    // The viewer merges its text into one node, so the press goes to the text's own bounds.
    private fun longPressInViewer(text: String) {
        compose
            .onNodeWithText(text, substring = true, useUnmergedTree = true)
            .assertIsDisplayed()
            .performTouchInput { longClick(durationMillis = 1500) }
        compose.onNodeWithTag("picture-whole").assertIsDisplayed()
    }

    @Test
    fun longPressOnTheCaptionOfAPictureInAMessageKeepsTheViewerOpen() =
        withPictureOpenedFromAMessage {
            longPressInViewer("Chart")
        }

    @Test
    fun longPressOnTheFailedSaveNoticeKeepsTheViewerOpen() {
        Robolectric.setupContentProvider(Gallery::class.java, MediaStore.AUTHORITY).apply {
            file = temp.newFile()
            refuse = true
        }
        withPictureOpenedFromAMessage {
            compose.onNodeWithContentDescription("Save image").performClick()
            compose.waitUntil(5000) {
                compose
                    .onAllNodesWithText("Couldn’t save", substring = true)
                    .fetchSemanticsNodes()
                    .isNotEmpty()
            }
            longPressInViewer("Couldn’t save")
        }
    }

    class Gallery : ContentProvider() {
        lateinit var file: File
        var refuse = false
        val operations = mutableListOf<String>()

        override fun onCreate() = true

        override fun getType(uri: Uri) = "image/png"

        override fun query(
            uri: Uri,
            projection: Array<out String>?,
            selection: String?,
            selectionArgs: Array<out String>?,
            sortOrder: String?,
        ): Cursor? = null

        override fun insert(uri: Uri, values: ContentValues?): Uri {
            check(values?.getAsInteger(MediaStore.Images.Media.IS_PENDING) == 1)
            operations += "insert"
            return Uri.withAppendedPath(uri, "1")
        }

        override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
            operations += "open"
            if (refuse) throw SecurityException()
            return ParcelFileDescriptor.open(file, ParcelFileDescriptor.parseMode(mode))
        }

        override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int {
            operations += "delete"
            return 1
        }

        override fun update(
            uri: Uri,
            values: ContentValues?,
            selection: String?,
            selectionArgs: Array<out String>?,
        ): Int {
            check(values?.getAsInteger(MediaStore.Images.Media.IS_PENDING) == 0)
            operations += "publish"
            return 1
        }
    }

    @Test
    fun pendingDocumentSaveSurvivesActivityRecreation() {
        val gallery =
            Robolectric.setupContentProvider(Gallery::class.java, "test.documents").apply {
                file = temp.newFile()
            }
        val bytes = byteArrayOf(1, 2, 3)
        val status = mutableStateOf(SaveStatus.Saving)
        val controller = Robolectric.buildActivity(ComponentActivity::class.java).setup()
        try {
            val original = ViewModelProvider(controller.get())[PictureExport::class.java]
            val directory = temp.newFolder()
            runBlocking { original.prepare(directory, HostImage("image/png", bytes), status) {} }
            controller.recreate()
            val restored = ViewModelProvider(controller.get())[PictureExport::class.java]
            assertSame(original, restored)
            restored.complete(
                directory,
                controller.get().contentResolver,
                Uri.parse("content://test.documents/shot.png"),
            )
            compose.waitUntil(5000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                status.value != SaveStatus.Saving
            }
            assertEquals(SaveStatus.Saved, status.value)
            assertArrayEquals(bytes, gallery.file.readBytes())
            assertNull(restored.pending)
        } finally {
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun freshViewModelRestoresOnlyTheExportReferenceAndCleansUpAfterResultOrCancel() {
        val gallery =
            Robolectric.setupContentProvider(Gallery::class.java, "test.restored").apply {
                file = temp.newFile()
            }
        val resolver = org.robolectric.RuntimeEnvironment.getApplication().contentResolver
        val directory = temp.newFolder()
        for (cancel in listOf(false, true)) {
            val bytes = if (cancel) byteArrayOf(9) else byteArrayOf(1, 2, 3)
            val state = SavedStateHandle()
            val before = PictureExport(state)
            runBlocking {
                before.prepare(
                    directory,
                    HostImage("image/png", bytes),
                    mutableStateOf(SaveStatus.Saving),
                ) {
                    assertArrayEquals(bytes, directory.listFiles()!!.single().readBytes())
                }
            }
            val snapshot = state.keys().associateWith { state.get<String>(it) }
            val after = PictureExport(SavedStateHandle(snapshot))
            assertNotNull(after.pending)
            after.complete(
                directory,
                resolver,
                if (cancel) null else Uri.parse("content://test.restored/photo.png"),
            )
            compose.waitUntil(5000) {
                org.robolectric.shadows.ShadowLooper.idleMainLooper()
                directory.listFiles()!!.isEmpty()
            }
            assertArrayEquals(byteArrayOf(1, 2, 3), gallery.file.readBytes())
            assertNull(after.pending)
        }
        assertEquals(listOf("open"), gallery.operations)
    }

    @Test
    fun failedSaveRemovesPendingItemAndRetryPublishesTheOriginalBytesOnce() {
        val gallery =
            Robolectric.setupContentProvider(Gallery::class.java, MediaStore.AUTHORITY).apply {
                file = temp.newFile()
                refuse = true
            }
        val full = Bitmap.createBitmap(120, 80, Bitmap.Config.ARGB_8888)
        val sampled = Bitmap.createScaledBitmap(full, 60, 40, false)
        val bytes =
            ByteArrayOutputStream()
                .also { full.compress(Bitmap.CompressFormat.PNG, 100, it) }
                .toByteArray()
        val image = HostImage("image/png", bytes)
        assertEquals("chart.png", pictureName("out/chart.txt", image.mediaType))
        compose.setContent {
            RiverPilotTheme { PictureViewer(sampled, "Chart", "chart.png", image) {} }
        }
        val save = compose.onNodeWithContentDescription("Save image")
        save.performClick()
        compose.waitUntil(5000) {
            compose
                .onAllNodesWithText("Couldn’t save", substring = true)
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        assertEquals(listOf("insert", "open", "delete"), gallery.operations)
        gallery.refuse = false
        save.performClick()
        compose.waitUntil(5000) {
            compose
                .onAllNodesWithContentDescription("Image saved")
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithContentDescription("Image saved").assertIsNotEnabled()
        assertEquals(
            listOf("insert", "open", "delete", "insert", "open", "publish"),
            gallery.operations,
        )
        assertArrayEquals(bytes, gallery.file.readBytes())
    }
}
