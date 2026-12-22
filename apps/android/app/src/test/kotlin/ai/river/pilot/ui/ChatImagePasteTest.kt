package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import android.app.Activity
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Intent
import android.database.Cursor
import android.graphics.Bitmap
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import androidx.activity.ComponentActivity
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextReplacement
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import java.io.File
import java.io.RandomAccessFile
import java.util.Base64
import java.util.concurrent.LinkedBlockingQueue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ChatImagePasteTest : RiverPilotJourneyBase() {
    @get:Rule val temp = TemporaryFolder()

    internal class ImageProvider : ContentProvider() {
        lateinit var image: File
        var mime = "image/png"
        var opens = 0
        var readable = true

        override fun onCreate() = true

        override fun getType(uri: Uri) = if (uri.lastPathSegment == "clip.mp4") "video/mp4" else mime

        override fun query(
            uri: Uri,
            projection: Array<out String>?,
            selection: String?,
            selectionArgs: Array<out String>?,
            sortOrder: String?,
        ): Cursor? = null

        override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
            opens++
            if (!readable) throw SecurityException("Test grant revoked")
            return ParcelFileDescriptor.open(image, ParcelFileDescriptor.MODE_READ_ONLY)
        }

        override fun insert(uri: Uri, values: ContentValues?): Uri? = null

        override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

        override fun update(
            uri: Uri,
            values: ContentValues?,
            selection: String?,
            selectionArgs: Array<out String>?,
        ) = 0
    }

    private val app
        get() = RuntimeEnvironment.getApplication()

    private val uri = Uri.parse("content://test.clip/screen.png")

    private fun provider() =
        Robolectric.setupContentProvider(ImageProvider::class.java, "test.clip").apply {
            image = temp.newFile()
        }

    @Test
    fun refusesNonImagesEvenWhenAdvertisedAsPictures() {
        val source = provider()
        source.image.writeText("not an image")
        source.mime = "text/plain"
        assertNull(readPastedImage(app.contentResolver, uri))
        assertNull(readPastedImage(app.contentResolver, Uri.fromFile(source.image)))
        assertEquals(0, source.opens)
        source.mime = "image/png"
        assertNull(readPastedImage(app.contentResolver, uri))
    }

    private fun putImageOnClipboard(): ImageProvider {
        val source = provider()
        source.image.outputStream().use {
            Bitmap.createBitmap(20, 20, Bitmap.Config.ARGB_8888)
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        app.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newUri(app.contentResolver, "example", uri))
        return source
    }

    @Test
    fun imageAppearsBeforeTheHostAnswersAndCancelIgnoresItsLateReply() {
        putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val started = CompletableDeferred<Unit>()
        val release = CompletableDeferred<Unit>()
        val completed = CompletableDeferred<Unit>()
        host.replyToCall = { _, call, _ ->
            if (call != "save_attachment") null
            else {
                started.complete(Unit)
                release.await()
                completed.complete(Unit)
                buildJsonObject {
                    put("path", "/saved/old")
                    put("name", "old.png")
                    put("mediaType", "image/png")
                }
            }
        }
        try {
            compose.onNodeWithTag("attach").performClick()
            compose.onNodeWithTag("paste-image").performClick()
            settled { started.isCompleted }
            compose.onNodeWithTag("pending-image").assertIsDisplayed()
            compose.onNodeWithTag("composer").performTextReplacement("Keep typing")
            compose.onNodeWithTag("attach").assertIsEnabled()
            compose.onNodeWithTag("send").assertIsNotEnabled()
            compose.onNodeWithTag("remove-attachment").performClick()
            compose.onNodeWithTag("pending-image").assertDoesNotExist()
            compose.onNodeWithTag("send").assertIsEnabled()
        } finally {
            release.complete(Unit)
        }
        settled { completed.isCompleted }
        compose.onNodeWithTag("composer").assertTextContains("Keep typing")
        assertTrue(draft.attachments.isEmpty() && draft.uploads.items.isEmpty())
        assertTrue(host.sends.isEmpty())
    }

    private fun choose(source: String, anchor: String = "attach") {
        compose.onNodeWithTag(anchor).performClick()
        compose.onNodeWithTag(source).performClick()
        compose.onNodeWithTag(source).assertDoesNotExist()
    }

    private fun finishPicker(vararg picks: Uri): Intent = compose.runOnIdle {
        val activity = ActivityLifecycleMonitorRegistry.getInstance()
            .getActivitiesInStage(Stage.RESUMED).single() as ComponentActivity
        val request = checkNotNull(shadowOf(activity).nextStartedActivityForResult)
        val result = Intent().apply {
            if (picks.size == 1) data = picks.single()
            if (picks.size > 1) {
                clipData = ClipData.newRawUri("picked", picks.first()).apply {
                    for (pick in picks.drop(1)) addItem(ClipData.Item(pick))
                }
            }
        }
        val code = if (picks.isEmpty()) Activity.RESULT_CANCELED else Activity.RESULT_OK
        assertTrue(activity.activityResultRegistry.dispatchResult(request.requestCode, code, result))
        request.intent
    }

    private fun acceptUploads(): LinkedBlockingQueue<Pair<String, String>> {
        val uploads = LinkedBlockingQueue<Pair<String, String>>()
        host.replyToCall = { computer, call, args ->
            if (call != "save_attachment") null
            else {
                val name = args.getValue("name").jsonPrimitive.content
                uploads.add(computer to name)
                buildJsonObject {
                    put("path", "/saved/$name")
                    put("name", name)
                    put("mediaType", args.getValue("mediaType"))
                }
            }
        }
        return uploads
    }

    @Test
    fun savedPickerRestoresOnceAndRejectsAResultForAnotherDraftOnTheSameComputer() {
        val provider = putImageOnClipboard()
        host = MobileFixtureHost(true, null)
        relay = RelayClient("wss://127.0.0.1/client", { host }, Dispatchers.Default.limitedParallelism(1))
        compose.runOnUiThread {
            model = AppModel(app, relay)
            model.store.start()
        }
        val key = mutableStateOf(ThreadKey(host.id, host.runningThread))
        val uploads = acceptUploads()
        val restoration = StateRestorationTester(compose)
        restoration.setContent {
            val draft = rememberMessageDraft(model, key.value, key.value)
            val attacher = rememberAttacher(model.store, host.id, draft, enabled = draft.ready)
            ComposerAttachButton(attacher, canAttach = draft.ready)
        }
        settled { model.messageDraft(key.value).ready && model.store.host(host.id)?.hasCurrentSnapshot == true }
        choose("attach-photos")
        restoration.emulateSavedInstanceStateRestore()
        finishPicker(uri)
        settled { model.messageDraft(key.value).attachments.isNotEmpty() }
        restoration.emulateSavedInstanceStateRestore()
        settled { model.messageDraft(key.value).ready && model.messageDraft(key.value).attachments.isNotEmpty() }
        choose("attach-files")
        compose.runOnIdle { key.value = ThreadKey(host.id, "different-draft") }
        settled { model.messageDraft(key.value).ready }
        finishPicker(Uri.parse("content://test.clip/other.png"))
        compose.waitForIdle()
        val other = model.messageDraft(key.value)
        assertTrue(other.attachments.isEmpty() && other.uploads.items.isEmpty())
        assertEquals(listOf(host.id to "screen.png"), uploads.toList())
        assertEquals(1, provider.opens)
    }

    @Test
    fun pickerReturningDuringReconnectShowsThePreviewAndWaitsForTheSameComputer() {
        putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val uploads = acceptUploads()
        choose("attach-photos")
        host.publishOffline()
        settled { model.store.host(key.host)?.online == false }
        finishPicker(uri)
        settled { draft.uploads.items.singleOrNull()?.thumbnail != null }
        compose.onNodeWithTag("pending-image").assertIsDisplayed()
        compose.onNodeWithTag("attach").assertIsNotEnabled()
        assertTrue(uploads.isEmpty())
        host.publishMacs(includeSecond = true)
        settled { draft.attachments.isNotEmpty() }
        assertEquals("/saved/screen.png", draft.attachments.single().path)
        assertEquals(listOf(key.host to "screen.png"), uploads.toList())
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun replyPicksMixedMediaThenMultipleFilesWithoutSending() {
        val source = putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val uploads = acceptUploads()
        choose("attach-photos")
        val movie = Uri.parse("content://test.clip/clip.mp4")
        val photos = finishPicker(uri, movie, uri)
        assertEquals(MediaStore.ACTION_PICK_IMAGES, photos.action)
        assertEquals(10, photos.getIntExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, 0))
        assertNull(photos.type)
        settled { draft.attachments.size == 2 }
        assertEquals(setOf("image/png", "video/mp4"), draft.attachments.map { it.mediaType }.toSet())
        source.mime = "text/plain"
        choose("attach-files")
        val files = finishPicker(Uri.parse("content://test.clip/a.txt"), Uri.parse("content://test.clip/b.txt"))
        assertEquals(Intent.ACTION_GET_CONTENT, files.action)
        assertTrue(files.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false))
        settled { draft.attachments.size == 4 }
        assertEquals(listOf("a.txt", "b.txt", "clip.mp4", "screen.png"), uploads.map { it.second }.sorted())
        assertTrue(uploads.all { it.first == key.host } && host.sends.isEmpty())
    }

    @Test
    @Config(sdk = [29])
    fun documentFallbackFiltersToMediaAndEnforcesTheTenItemReplyLimit() {
        val source = provider()
        connect()
        val draft = model.messageDraft(open(host.runningThread))
        choose("attach-photos")
        val tooMany = List(11) { Uri.parse("content://test.clip/$it.png") }
        val intent = finishPicker(*tooMany.toTypedArray())
        assertEquals(Intent.ACTION_OPEN_DOCUMENT, intent.action)
        assertTrue(intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false))
        assertEquals(setOf("image/*", "video/*"), intent.getStringArrayExtra(Intent.EXTRA_MIME_TYPES)?.toSet())
        compose.onNodeWithTag("attach-status").assertTextContains(app.getString(R.string.attach_pick_limit, 10))
        assertTrue(draft.attachments.isEmpty() && draft.uploads.items.isEmpty())
        assertEquals(0, source.opens)
    }

    @Test
    @Config(qualifiers = "w400dp-h800dp")
    fun newDraftCancellationLeavesDestinationUnpinnedAndPendingFilesCountAgainstTheLimit() {
        val source = putImageOnClipboard()
        connect()
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        val draft = model.messageDraft(null)
        val anchor = "new-thread-attach"
        choose("attach-photos", anchor)
        assertEquals(4, finishPicker().getIntExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, 0))
        compose.waitForIdle()
        assertNull(draft.creation)
        assertTrue(draft.attachments.isEmpty() && draft.uploads.items.isEmpty())
        compose.onNodeWithTag("new-message-text").performTextReplacement("Keep this")
        compose.runOnIdle {
            draft.attachments = List(2) { Attachment("/saved/$it", "$it.txt", "text/plain") }
        }
        source.readable = false
        choose("attach-files", anchor)
        finishPicker(Uri.parse("content://test.clip/denied.png"))
        settled { draft.uploads.items.singleOrNull()?.problem == R.string.attach_failed }
        choose("attach-files", anchor)
        finishPicker(uri, Uri.parse("content://test.clip/extra.png"))
        compose.waitForIdle()
        assertEquals(1, source.opens)
        assertEquals(1, draft.uploads.items.size)
        source.readable = true
        val uploads = acceptUploads()
        choose("attach-photos", anchor)
        val single = finishPicker(uri)
        assertEquals(MediaStore.ACTION_PICK_IMAGES, single.action)
        assertTrue(!single.hasExtra(MediaStore.EXTRA_PICK_IMAGES_MAX))
        settled { draft.attachments.size == 3 && draft.uploads.items.size == 1 }
        compose.onNodeWithTag(anchor).assertIsNotEnabled()
        compose.onNodeWithTag("new-message-text").assertTextContains("Keep this")
        assertEquals(listOf(host.id to "screen.png"), uploads.toList())
        assertTrue(host.creations.isEmpty())
    }

    @Test
    @Config(qualifiers = "w400dp-h800dp")
    fun stalePickerResultCannotFollowANewDraftDestination() {
        val source = provider()
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.host(host.secondHost)?.hasCurrentSnapshot == true }
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        val draft = model.messageDraft(null)
        compose.runOnIdle { draft.creation = NewThreadOptions(host.id) }
        choose("attach-photos", "new-thread-attach")
        compose.runOnIdle { draft.creation = NewThreadOptions(host.secondHost) }
        finishPicker(uri)
        val error = app.getString(R.string.attach_destination_changed)
        settled { compose.onAllNodesWithText(error).fetchSemanticsNodes().isNotEmpty() }
        assertEquals(host.secondHost, draft.creation?.host)
        assertTrue(draft.attachments.isEmpty() && draft.uploads.items.isEmpty())
        assertEquals(0, source.opens)
    }

    @Test
    fun oversizedPhotoIsRemovableAndNeverReachesTheHost() {
        val source = provider()
        RandomAccessFile(source.image, "rw").use { it.setLength(ThreadStore.ATTACHMENT_LIMIT + 1L) }
        connect()
        val draft = model.messageDraft(open(host.runningThread))
        val uploads = acceptUploads()
        choose("attach-photos")
        finishPicker(uri)
        settled { draft.uploads.items.singleOrNull()?.problem == R.string.attach_too_large }
        compose.onNodeWithTag("remove-attachment").performClick()
        assertTrue(uploads.isEmpty() && draft.canSubmit)
    }

    @Test
    fun missingPickerLeavesTheMenuDismissedAndOtherSourcesUsable() {
        connect()
        open(host.runningThread)
        shadowOf(app).checkActivities(true)
        try {
            choose("attach-photos")
            compose.onNodeWithTag("attach-status").assertTextContains(app.getString(R.string.attach_picker_unavailable))
        } finally {
            shadowOf(app).checkActivities(false)
        }
        choose("attach-files")
        assertEquals(Intent.ACTION_GET_CONTENT, finishPicker().action)
    }

    @Test
    fun aThirdThumbnailDoesNotWaitForTheFirstAndReceiptsPreservePendingImages() {
        putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val release = CompletableDeferred<Unit>()
        val started = CompletableDeferred<Unit>()
        host.replyToCall = { _, call, _ ->
            if (call != "save_attachment") null
            else {
                started.complete(Unit)
                release.await()
                buildJsonObject {
                    put("path", "/saved/first")
                    put("name", "screen.png")
                    put("mediaType", "image/png")
                }
            }
        }
        try {
            val finish =
                compose.runOnIdle {
                    draft.text = "Earlier message"
                    val receipt = draft.submit()
                    for (n in 1..3) draft.uploads.add(
                        model.store,
                        key.host,
                        app.contentResolver,
                        Uri.parse("content://test.clip/$n.png"),
                        false,
                    )
                    receipt
                }
            settled {
                started.isCompleted && draft.uploads.items.count { it.thumbnail != null } == 3
            }
            compose.runOnIdle {
                assertTrue(finish(true))
                assertEquals("", draft.text)
                assertEquals(3, draft.uploads.items.size)
                draft.discard()
                assertTrue(draft.canSubmit)
            }
        } finally {
            release.complete(Unit)
        }
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun newImageConfirmedBeforeOutboxReceiptDoesNotResendPreviousContent() {
        putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val replies = LinkedBlockingQueue<String>()
        host.replyToCall = { _, call, _ ->
            if (call != "save_attachment") null
            else {
                replies.add("saved")
                buildJsonObject {
                    put("path", "/saved/current")
                    put("name", "screen.png")
                    put("mediaType", "image/png")
                }
            }
        }
        for (accepted in listOf(true, false)) {
            val finish =
                compose.runOnIdle {
                    draft.discard()
                    draft.text = "Earlier message"
                    val receipt = draft.submit()
                    draft.uploads.add(model.store, key.host, app.contentResolver, uri, false)
                    receipt
                }
            settled { replies.isNotEmpty() }
            replies.clear()
            compose.runOnIdle { assertTrue(finish(accepted)) }
            settled { draft.attachments.isNotEmpty() && draft.uploads.items.isEmpty() }
            assertEquals(if (accepted) "" else "Earlier message", draft.text)
            assertEquals("/saved/current", draft.attachments.single().path)
        }
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun retryUsesTheOriginalPickAndKeepsTheDraft() {
        val source = putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        host.replyToCall = { _, call, _ ->
            if (call != "save_attachment") null
            else
                buildJsonObject {
                    put("path", "/saved/retried")
                    put("name", "screen.png")
                    put("mediaType", "image/png")
                }
        }
        source.readable = false
        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("paste-image").performClick()
        settled { draft.uploads.items.singleOrNull()?.problem != null }
        compose.onNodeWithTag("composer").performTextReplacement("Keep this")
        app.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText("other", "new"))
        source.readable = true
        compose.onNodeWithTag("retry-attachment").performClick()
        settled { draft.attachments.isNotEmpty() }
        compose.onNodeWithTag("composer").assertTextContains("Keep this")
        compose.onNodeWithTag("send").assertIsEnabled()
        assertEquals("/saved/retried", draft.attachments.single().path)
        assertEquals(2, source.opens)
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun onlyExplicitPasteWithAValidGrantStagesTheImageWithoutSending() {
        val source = putImageOnClipboard()
        connect()
        val key = open(host.runningThread)
        val uploads = LinkedBlockingQueue<Pair<String, JsonObject>>()
        host.replyToCall = { computer, call, args ->
            if (call != "save_attachment") null
            else {
                uploads.add(computer to args)
                buildJsonObject {
                    put("path", "/saved/image")
                    put("name", "screen.png")
                    put("mediaType", "image/png")
                }
            }
        }
        val prompt = "Keep the draft through a failed paste"
        val composer = compose.onNodeWithTag("composer")
        composer.performTextReplacement(prompt)
        val draft = model.messageDraft(key)
        val attach = compose.onNodeWithTag("attach")
        attach.performClick()
        assertEquals(0, source.opens)
        assertTrue(uploads.isEmpty())
        source.readable = false
        compose.onNodeWithTag("paste-image").performClick()
        val error = app.getString(R.string.attach_paste_unavailable)
        settled { compose.onAllNodesWithText(error).fetchSemanticsNodes().isNotEmpty() }
        assertEquals(1, source.opens)
        assertTrue(uploads.isEmpty() && draft.attachments.isEmpty())
        composer.assertTextContains(prompt)
        source.readable = true
        attach.performClick()
        compose.onNodeWithTag("paste-image").performClick()
        settled { draft.attachments.isNotEmpty() }
        assertEquals("/saved/image", draft.attachments.single().path)
        composer.assertTextContains(prompt)
        assertTrue(host.sends.isEmpty())
        val (computer, args) = uploads.single()
        assertEquals(key.host, computer)
        assertEquals("image/png", args.getValue("mediaType").jsonPrimitive.content)
        assertArrayEquals(
            source.image.readBytes(),
            Base64.getDecoder().decode(args.getValue("bytesBase64").jsonPrimitive.content),
        )
    }
}
