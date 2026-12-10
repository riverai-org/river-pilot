package ai.river.pilot.ui

import ai.river.pilot.kit.StoreError
import ai.river.pilot.kit.ThreadStore
import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class PickedFileTest {
    @get:Rule val temporary = TemporaryFolder()

    private class FakeDocumentProvider : ContentProvider() {
        var displayName: String? = null
        var reportedSize: Long? = null
        var mimeType: String? = null
        var file: File? = null
        var returnNullCursor = false

        override fun onCreate(): Boolean = true

        override fun query(
            uri: Uri,
            projection: Array<out String>?,
            selection: String?,
            selectionArgs: Array<out String>?,
            sortOrder: String?,
        ): Cursor? {
            if (returnNullCursor) return null
            val cursor = MatrixCursor(arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE))
            cursor.addRow(arrayOf<Any?>(displayName, reportedSize))
            return cursor
        }

        override fun getType(uri: Uri): String? = mimeType

        override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
            val target = file ?: throw FileNotFoundException("no file")
            return ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY)
        }

        override fun insert(uri: Uri, values: ContentValues?): Uri? = null

        override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
            0

        override fun update(
            uri: Uri,
            values: ContentValues?,
            selection: String?,
            selectionArgs: Array<out String>?,
        ): Int = 0
    }

    private lateinit var provider: FakeDocumentProvider
    private val authority = "ai.river.pilot.test.docs"
    private val resolver
        get() = RuntimeEnvironment.getApplication().contentResolver

    @Before
    fun setUp() {
        provider = Robolectric.setupContentProvider(FakeDocumentProvider::class.java, authority)
    }

    @Test
    fun readsDisplayNameMimeTypeAndBytes() {
        val payload = "hello attachment".toByteArray()
        val target = temporary.newFile("sample.txt").apply { writeBytes(payload) }
        provider.displayName = "Notes.txt"
        provider.reportedSize = payload.size.toLong()
        provider.mimeType = "text/plain"
        provider.file = target

        val picked = PickedFile.read(resolver, Uri.parse("content://$authority/doc/1"))
        assertEquals("Notes.txt", picked.name)
        assertEquals("text/plain", picked.mediaType)
        assertArrayEquals(payload, picked.bytes)
    }

    @Test
    fun rejectsOversizedFileFromColumnMetadataBeforeReadingStream() {
        provider.displayName = "huge.bin"
        provider.reportedSize = ThreadStore.ATTACHMENT_LIMIT.toLong() + 1L
        provider.file = null // Proves openFile is not even reached.

        assertThrows(StoreError.AttachmentTooLarge::class.java) {
            PickedFile.read(resolver, Uri.parse("content://$authority/doc/2"))
        }
    }

    @Test
    fun rejectsOversizedFileWhileStreamingWhenSizeMetadataIsMissing() {
        val target =
            temporary.newFile("overflow.bin").apply {
                writeBytes(ByteArray(ThreadStore.ATTACHMENT_LIMIT + 1))
            }
        provider.displayName = "overflow.bin"
        provider.reportedSize = null
        provider.file = target

        assertThrows(StoreError.AttachmentTooLarge::class.java) {
            PickedFile.read(resolver, Uri.parse("content://$authority/doc/3"))
        }
    }

    @Test
    fun fallsBackToUriPathSegmentAndOctetStreamWhenMetadataAbsent() {
        val payload = byteArrayOf(1, 2, 3)
        val target = temporary.newFile("raw.bin").apply { writeBytes(payload) }
        provider.returnNullCursor = true
        provider.mimeType = null
        provider.file = target

        val picked = PickedFile.read(resolver, Uri.parse("content://$authority/folder/archive.tar"))
        assertEquals("archive.tar", picked.name)
        assertEquals("application/octet-stream", picked.mediaType)
        assertArrayEquals(payload, picked.bytes)
    }

    @Test
    fun throwsIoExceptionWhenStreamCannotBeOpened() {
        provider.displayName = "missing.txt"
        provider.reportedSize = 10L
        provider.file = null

        assertThrows(IOException::class.java) {
            PickedFile.read(resolver, Uri.parse("content://$authority/doc/4"))
        }
    }

    @Test
    fun pictureSourceReadsRelativePathsOnlyWhenCwdIsKnown() {
        val scope = TestScope()
        val relay =
            ai.river.pilot.kit.RelayClient(
                "wss://unused.invalid/client",
                { throw IOException("unused") },
                StandardTestDispatcher(scope.testScheduler),
            )
        val store =
            ThreadStore(relay, scope.backgroundScope, StandardTestDispatcher(scope.testScheduler))

        val withCwd = PictureSource(store, "mac", "/Users/dev/repo")
        assertTrue(withCwd.reads("out/chart.png"))
        assertTrue(withCwd.reads("/abs/pic.png"))
        assertTrue(withCwd.reads("~/pic.png"))

        val withoutCwd = PictureSource(store, "mac", null)
        assertFalse(withoutCwd.reads("out/chart.png"))
        assertTrue(withoutCwd.reads("/abs/pic.png"))
        assertTrue(withoutCwd.reads("~"))
        assertTrue(withoutCwd.reads("~/pic.png"))
    }
}
